use std::collections::{BTreeMap, HashSet};

use escape_llm::{Activation, ModelInfo, ModelStatus, Protocol};
use escape_tools::key_health::{
    KeyHealthModel, KeyHealthProvider, KeyHealthProviderModelStats, KeyHealthQuery,
    KeyHealthSubagentModelOverrides,
};

/// Soft cap on models returned per provider when neither `provider` nor `query`
/// filters are supplied, keeping unfiltered `key_health` output compact while
/// advertising `totalModels` + `truncated: true`.
const MAX_UNFILTERED_MODELS_PER_PROVIDER: usize = 30;

use crate::runtime::Runtime;
use crate::subagent::settings::normalize_model_ref;

use super::{env_key_present, same_provider};

fn hidden_model_refs(models_section: &serde_json::Value) -> HashSet<String> {
    let mut hidden = HashSet::new();
    match models_section.get("hidden") {
        Some(serde_json::Value::Array(items)) => {
            for item in items {
                if let Some(reference) = item.as_str() {
                    hidden.insert(normalize_model_ref(reference));
                }
            }
        }
        Some(serde_json::Value::Object(map)) => {
            for (reference, flag) in map {
                if flag.as_bool() == Some(true) {
                    hidden.insert(normalize_model_ref(reference));
                }
            }
        }
        _ => {}
    }
    hidden
}

fn model_notes_map(models_section: &serde_json::Value) -> BTreeMap<String, String> {
    let mut notes = BTreeMap::new();
    if let Some(map) = models_section
        .get("notes")
        .and_then(serde_json::Value::as_object)
    {
        for (reference, note) in map {
            if let Some(text) = note.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                notes.insert(normalize_model_ref(reference), text.to_owned());
            }
        }
    }
    notes
}

fn has_direct_google_access(runtime: &Runtime, credentials: &[serde_json::Value]) -> bool {
    if runtime
        .inner
        .config
        .config
        .merged()
        .get("providers")
        .and_then(serde_json::Value::as_object)
        .is_some_and(|p| p.contains_key("google"))
    {
        return true;
    }
    if credentials.iter().any(|entry| {
        entry
            .get("integrationID")
            .and_then(serde_json::Value::as_str)
            == Some("google")
            && entry
                .pointer("/value/type")
                .and_then(serde_json::Value::as_str)
                != Some("oauth")
    }) {
        return true;
    }
    env_key_present(runtime, "google")
}

fn merged_catalog_models(runtime: &Runtime, credentials: &[serde_json::Value]) -> Vec<ModelInfo> {
    let mut dynamic = runtime.inner.config.client.dynamic_models();
    if let Some(harness) = runtime.harness_turn() {
        dynamic.extend(harness.dynamic_models());
    }
    let direct_google = has_direct_google_access(runtime, credentials);
    let mut all = runtime.inner.config.catalog.current().models();
    if !direct_google {
        all.retain(|m| !same_provider(&m.provider_id, "google"));
    }
    for extra in dynamic {
        if let Some(pos) = all
            .iter()
            .position(|m| m.provider_id == extra.provider_id && m.id == extra.id)
        {
            all[pos] = extra;
        } else {
            all.push(extra);
        }
    }
    all
}

const SUBAGENT_ROLES: &[&str] = &[
    "docs",
    "explore",
    "foreman",
    "general",
    "heavy",
    "organizer",
    "ui",
];

fn collect_agent_models(
    config: &escape_config::ConfigService,
    settings: &crate::subagent::settings::SubagentSettings,
) -> BTreeMap<String, String> {
    let defaults = crate::subagent::settings::model_defaults(config, settings);
    let mut agent_models = BTreeMap::new();
    for id in [
        "engineer",
        "architect",
        "review",
        "organizer",
        "heavy",
        "foreman",
        "general",
        "explore",
        "ui",
        "docs",
    ] {
        if let Some(reference) = defaults.agent_models.get(id) {
            agent_models.insert(id.to_owned(), reference.clone());
        } else if let Some(reference) = defaults.policy_models.get(id) {
            agent_models.insert(id.to_owned(), reference.clone());
        } else if id == "organizer"
            && let Some(reference) = settings
                .models
                .chains
                .get("organizer")
                .and_then(|c| c.iter().map(|s| s.trim()).find(|s| !s.is_empty()))
        {
            agent_models.insert(id.to_owned(), reference.to_owned());
        }
    }
    if let Some(default_model) = defaults.default_model {
        agent_models.insert("default".to_owned(), default_model);
    }
    agent_models
}

fn is_selectable_model(
    model: &ModelInfo,
    catalog: &escape_llm::Catalog,
    harness: Option<&dyn crate::runtime::HarnessTurnHook>,
) -> bool {
    let is_chat = model.kind.as_deref().is_none_or(|kind| kind == "chat");
    let harness_served = harness.is_some_and(|hook| {
        hook.handles(&escape_types::ModelRef::new(
            model.provider_id.clone(),
            model.id.clone(),
        ))
    });
    is_chat
        && model.enabled
        && (model.protocol != Protocol::Unsupported || harness_served)
        && model.status != ModelStatus::Deprecated
        && model.capabilities.tools
        && catalog
            .provider(&model.provider_id)
            .is_none_or(|p| p.activation != Activation::Disabled)
}

fn sort_provider_models(
    by_provider: &mut BTreeMap<String, Vec<KeyHealthModel>>,
    chain_order: &BTreeMap<String, usize>,
) {
    for models in by_provider.values_mut() {
        models.sort_by(|left, right| {
            let left_rank = chain_order
                .get(&normalize_model_ref(&left.reference))
                .copied()
                .unwrap_or(usize::MAX);
            let right_rank = chain_order
                .get(&normalize_model_ref(&right.reference))
                .copied()
                .unwrap_or(usize::MAX);
            right
                .favorite
                .cmp(&left.favorite)
                .then_with(|| left_rank.cmp(&right_rank))
                .then_with(|| left.model_id.cmp(&right.model_id))
        });
    }
}

pub(super) struct ModelInventory {
    pub(super) by_provider: BTreeMap<String, Vec<KeyHealthModel>>,
    pub(super) provider_stats: BTreeMap<String, KeyHealthProviderModelStats>,
    pub(super) agent_models: BTreeMap<String, String>,
    pub(super) chain: Vec<String>,
    pub(super) chains: BTreeMap<String, Vec<String>>,
    pub(super) favorites: Vec<String>,
}

pub(super) async fn collect_model_inventory(
    runtime: &Runtime,
    providers: &[KeyHealthProvider],
    query: &KeyHealthQuery,
    active_model_ref: Option<&str>,
    overrides: Option<&KeyHealthSubagentModelOverrides>,
    now_ms: i64,
) -> ModelInventory {
    let provider_filter = query.provider.as_deref();
    let search_needle = query
        .query
        .as_deref()
        .map(|q| q.trim().to_ascii_lowercase())
        .filter(|q| !q.is_empty());
    let config = &runtime.inner.config.config;
    let catalog = runtime.inner.config.catalog.current();
    let settings = crate::subagent::load_settings(config);
    let models_section = config.models_section();
    let hidden = hidden_model_refs(&models_section);
    let favorite_list = settings.models.favorites.clone();
    let favorites: HashSet<String> = favorite_list
        .iter()
        .map(|reference| normalize_model_ref(reference))
        .collect();
    let notes = model_notes_map(&models_section);
    let chain_order: BTreeMap<String, usize> = settings
        .models
        .chain
        .iter()
        .enumerate()
        .map(|(idx, reference)| (normalize_model_ref(reference), idx))
        .collect();
    let credentials = match runtime.inner.config.store.list_credentials().await {
        Ok(rows) => rows,
        Err(error) => {
            tracing::warn!(error = %error, "key_health failed to list credentials");
            Vec::new()
        }
    };
    let unavail_map: BTreeMap<String, _> =
        runtime.model_health().entries(now_ms).into_iter().collect();
    let usage = match &settings.models.quota {
        Some(quota) => {
            let window_ms = i64::from(quota.window_hours) * 3_600_000;
            match runtime
                .inner
                .config
                .store
                .model_usage(now_ms.saturating_sub(window_ms))
                .await
            {
                Ok(rows) => Some(rows),
                Err(error) => {
                    tracing::warn!(error = %error, "key_health failed to load model usage for quotas");
                    None
                }
            }
        }
        None => None,
    };

    let mut by_provider: BTreeMap<String, Vec<KeyHealthModel>> = BTreeMap::new();
    let mut selectable_refs: HashSet<String> = HashSet::new();
    let harness = runtime.harness_turn();
    for model in merged_catalog_models(runtime, &credentials) {
        if !is_selectable_model(&model, &catalog, harness.as_deref()) {
            continue;
        }
        let reference = format!("{}/{}", model.provider_id, model.id);
        let norm = normalize_model_ref(&reference);
        // Track all selectable catalog refs across providers so `provider` filters
        // and chat-picker `hidden` entries do not erase global `chain`/`agentModels`.
        selectable_refs.insert(norm.clone());
        let Some(matched_provider) = providers
            .iter()
            .find(|p| same_provider(&p.provider_id, &model.provider_id))
            .map(|p| p.provider_id.clone())
        else {
            continue;
        };
        if provider_filter.is_some_and(|filter| !same_provider(&matched_provider, filter)) {
            continue;
        }
        if hidden.contains(&norm) {
            continue;
        }
        let built = build_key_health_model(
            &model,
            reference,
            &norm,
            &favorites,
            &notes,
            unavail_map.get(&norm),
            settings.models.quota.as_ref(),
            usage.as_deref(),
        );
        if let Some(needle) = search_needle.as_deref()
            && !model_matches_query(&matched_provider, &built, needle)
        {
            continue;
        }
        by_provider.entry(matched_provider).or_default().push(built);
    }
    let mut pinned_top: HashSet<String> = HashSet::new();
    if let Some(active) = active_model_ref {
        pinned_top.insert(normalize_model_ref(active));
    }
    if let Some(ov) = overrides {
        if let Some(def) = ov.default_model.as_deref() {
            pinned_top.insert(normalize_model_ref(def));
        }
        for m in ov.agents.values() {
            pinned_top.insert(normalize_model_ref(m));
        }
    }
    sort_provider_models(&mut by_provider, &chain_order);
    let agent_models = collect_agent_models(config, &settings);
    let use_curated_scope = query.curated_only || settings.models.restrict_coordinators;
    if use_curated_scope {
        let role_allowlists = collect_role_allowlists(config, &settings, query.curated_only);
        scope_to_curated_models(&mut by_provider, &role_allowlists);
    }

    let mut provider_stats = BTreeMap::new();
    let should_cap = provider_filter.is_none() && search_needle.is_none() && !query.curated_only;
    if should_cap {
        for (provider_id, models) in &mut by_provider {
            let total = models.len();
            if total > MAX_UNFILTERED_MODELS_PER_PROVIDER {
                // Keep active session / override / favorite / chain / noted
                // entries before alphabetical overflow so the user's active
                // model is never truncated away.
                let mut prioritized = Vec::with_capacity(total);
                let mut rest = Vec::new();
                for m in std::mem::take(models) {
                    let norm = normalize_model_ref(&m.reference);
                    if pinned_top.contains(&norm)
                        || m.favorite
                        || chain_order.contains_key(&norm)
                        || m.note.is_some()
                    {
                        prioritized.push(m);
                    } else {
                        rest.push(m);
                    }
                }
                prioritized.extend(rest);
                prioritized.truncate(MAX_UNFILTERED_MODELS_PER_PROVIDER);
                *models = prioritized;
                provider_stats.insert(
                    provider_id.clone(),
                    KeyHealthProviderModelStats {
                        total_models: total,
                        truncated: true,
                    },
                );
            }
        }
    }

    build_curated_inventory(
        agent_models,
        &settings,
        &selectable_refs,
        by_provider,
        provider_stats,
        favorite_list,
    )
}

fn model_matches_query(provider_id: &str, model: &KeyHealthModel, needle: &str) -> bool {
    let haystack = [
        provider_id,
        model.model_id.as_str(),
        model.reference.as_str(),
        model.name.as_str(),
        model.note.as_deref().unwrap_or(""),
    ];
    if haystack
        .iter()
        .any(|field| field.to_ascii_lowercase().contains(needle))
    {
        return true;
    }
    // Also match multi-token queries (e.g. "fireworks deepseek flash") when every
    // whitespace-separated token appears in at least one field.
    let tokens: Vec<&str> = needle.split_whitespace().collect();
    tokens.len() > 1
        && tokens.iter().all(|tok| {
            haystack
                .iter()
                .any(|field| field.to_ascii_lowercase().contains(tok))
        })
}

#[allow(clippy::too_many_arguments)]
fn build_key_health_model(
    model: &ModelInfo,
    reference: String,
    norm: &str,
    favorites: &HashSet<String>,
    notes: &BTreeMap<String, String>,
    unavail: Option<&escape_llm::Unavailable>,
    quota: Option<&crate::subagent::settings::QuotaPolicy>,
    usage: Option<&[escape_store::ModelUsageRow]>,
) -> KeyHealthModel {
    let quota_state = quota
        .zip(usage)
        .and_then(|(policy, rows)| policy.evaluate(&reference, rows));
    let quota_reserve_percent = quota_state
        .and_then(|_| quota.map(|policy| policy.reserve_percent))
        .filter(|pct| *pct > 0);
    let first_cost = model.cost.first();
    KeyHealthModel {
        model_id: model.id.clone(),
        reference,
        name: model.name.clone(),
        context_limit: Some(model.limit.context),
        output_limit: Some(model.limit.output),
        tools: model.capabilities.tools,
        variants: model.variants.iter().map(|v| v.id.clone()).collect(),
        cost_input_usd: first_cost.map(|c| c.input),
        cost_output_usd: first_cost.map(|c| c.output),
        favorite: favorites.contains(norm),
        note: notes.get(norm).cloned(),
        unavailable_kind: unavail.map(|u| u.kind.as_str().to_owned()),
        unavailable_until_ms: unavail.map(|u| u.until_ms),
        remaining_percent: quota_state.and_then(|s| s.remaining_percent),
        remaining_requests: quota_state.and_then(|s| s.remaining_requests),
        quota_reserve_percent,
        quota_limited: quota_state.map(|s| s.limited),
        allowed_agents: Vec::new(),
    }
}

fn collect_role_allowlists(
    config: &escape_config::ConfigService,
    settings: &crate::subagent::settings::SubagentSettings,
    curated_only: bool,
) -> Vec<(&'static str, Option<HashSet<String>>)> {
    SUBAGENT_ROLES
        .iter()
        .map(|&role| {
            let defaults =
                crate::subagent::settings::model_defaults_for_agent(config, settings, role);
            let allowed = if curated_only {
                settings.models.curated_models_for(role, &defaults)
            } else {
                settings.models.coordinator_allowlist_for(role, &defaults)
            }
            .map(|list| list.into_iter().map(|r| normalize_model_ref(&r)).collect());
            (role, allowed)
        })
        .collect()
}

fn scope_to_curated_models(
    by_provider: &mut BTreeMap<String, Vec<KeyHealthModel>>,
    role_allowlists: &[(&'static str, Option<HashSet<String>>)],
) {
    let all_roles_restricted = role_allowlists.iter().all(|(_, list)| list.is_some());
    if all_roles_restricted {
        let union: HashSet<String> = role_allowlists
            .iter()
            .filter_map(|(_, list)| list.as_ref())
            .flat_map(|list| list.iter().cloned())
            .collect();
        by_provider.retain(|_, models| {
            models.retain(|model| union.contains(&normalize_model_ref(&model.reference)));
            !models.is_empty()
        });
    }
    for models in by_provider.values_mut() {
        for model in models.iter_mut() {
            let norm = normalize_model_ref(&model.reference);
            let permitted: Vec<String> = role_allowlists
                .iter()
                .filter(|(_, list)| list.as_ref().is_none_or(|allowed| allowed.contains(&norm)))
                .map(|(role, _)| (*role).to_owned())
                .collect();
            if permitted.len() < SUBAGENT_ROLES.len() {
                model.allowed_agents = permitted;
            }
        }
    }
}

fn build_curated_inventory(
    raw_agent_models: BTreeMap<String, String>,
    settings: &crate::subagent::settings::SubagentSettings,
    selectable_refs: &HashSet<String>,
    by_provider: BTreeMap<String, Vec<KeyHealthModel>>,
    provider_stats: BTreeMap<String, KeyHealthProviderModelStats>,
    favorite_list: Vec<String>,
) -> ModelInventory {
    let is_listed_usable =
        |reference: &str| selectable_refs.contains(&normalize_model_ref(reference));
    let chain = settings
        .models
        .chain
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty() && is_listed_usable(s))
        .map(str::to_owned)
        .collect();
    let chains = settings
        .models
        .chains
        .iter()
        .filter_map(|(agent, list)| {
            let kept: Vec<String> = list
                .iter()
                .map(|s| s.trim())
                .filter(|s| !s.is_empty() && is_listed_usable(s))
                .map(str::to_owned)
                .collect();
            (!kept.is_empty()).then_some((agent.clone(), kept))
        })
        .collect();
    let favorites = favorite_list
        .into_iter()
        .filter(|reference| is_listed_usable(reference))
        .collect();
    let agent_models = raw_agent_models
        .into_iter()
        .filter(|(_, reference)| is_listed_usable(reference))
        .collect();

    ModelInventory {
        by_provider,
        provider_stats,
        agent_models,
        chain,
        chains,
        favorites,
    }
}
