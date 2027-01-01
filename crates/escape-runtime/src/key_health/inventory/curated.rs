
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
