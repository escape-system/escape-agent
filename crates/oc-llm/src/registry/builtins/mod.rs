//! Declarative catalog of built-in LLM provider plugins.

mod primary;
mod secondary;

use std::sync::Arc;

use serde_json::json;

use crate::catalog::discovery::DiscoveryApi;
use crate::catalog::refresh::{NOUS_PROVIDER_ID, apply_builtin_providers};
use crate::provider_quota_capability;

use super::traits::{
    DescriptorPlugin, DiscoveryAuthKind, DiscoveryEndpointSpec, IntegrationAuthSpec,
    ProviderDescriptor, ProviderPlugin, ProviderRateDefaults,
};

pub(super) struct BuiltinEntry {
    pub(super) id: &'static str,
    pub(super) display_name: &'static str,
    pub(super) aliases: &'static [&'static str],
    pub(super) package: Option<&'static str>,
    pub(super) base_url: Option<&'static str>,
    pub(super) env_vars: &'static [&'static str],
    pub(super) partners: &'static [&'static str],
    pub(super) discovery: Option<DiscoveryDef>,
    pub(super) rate_defaults: Option<ProviderRateDefaults>,
    pub(super) oauth: bool,
    pub(super) builtin_owner: bool,
    pub(super) tos_safe: bool,
    pub(super) control_plane_route: Option<&'static str>,
}

pub(super) struct DiscoveryDef {
    pub(super) api: DiscoveryApi,
    pub(super) base_url: &'static str,
    pub(super) package: Option<&'static str>,
    pub(super) auth: DiscoveryAuthKindDef,
    pub(super) headers: &'static [(&'static str, &'static str)],
}

pub(super) enum DiscoveryAuthKindDef {
    Bearer,
    Header(&'static str),
    Query(&'static str),
}

const DEFAULT_MIN_REFRESH_MS: u64 = 300_000;

fn build_descriptor(entry: &BuiltinEntry) -> ProviderDescriptor {
    let (cap, note) = if entry.id == "antigravity-acp" || entry.id == "antigravity" {
        (
            crate::quota::QuotaCapability::LiveApi,
            Some("Antigravity managed quota"),
        )
    } else {
        provider_quota_capability(entry.id)
    };

    let mut desc = ProviderDescriptor::new(entry.id, entry.display_name)
        .with_aliases(entry.aliases.iter().copied())
        .with_env(entry.env_vars.iter().copied())
        .with_subscription_partners(entry.partners.iter().copied())
        .with_quota(cap, note)
        .with_builtin_catalog_owner(entry.builtin_owner)
        .with_control_plane(entry.tos_safe, entry.control_plane_route);

    if let Some(pkg) = entry.package {
        desc = desc.with_route(pkg, entry.base_url);
    }
    if let Some(rate) = entry.rate_defaults {
        desc = desc.with_rate_defaults(rate);
    }
    if let Some(d) = &entry.discovery {
        let auth = match d.auth {
            DiscoveryAuthKindDef::Bearer => DiscoveryAuthKind::Bearer,
            DiscoveryAuthKindDef::Header(h) => DiscoveryAuthKind::header(h),
            DiscoveryAuthKindDef::Query(q) => DiscoveryAuthKind::query(q),
        };
        desc = desc.with_discovery(DiscoveryEndpointSpec {
            api: d.api,
            base_url: d.base_url.to_owned(),
            package: d.package.map(str::to_owned),
            auth,
            extra_headers: d
                .headers
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect(),
            min_refresh_interval_ms: DEFAULT_MIN_REFRESH_MS,
        });
    }

    let mut methods = Vec::new();
    if entry.oauth {
        methods.push(IntegrationAuthSpec::oauth("OAuth"));
    }
    methods.push(IntegrationAuthSpec::key("API Key"));
    for env_var in entry.env_vars {
        methods.push(IntegrationAuthSpec::env(*env_var, *env_var));
    }
    desc = desc.with_integration_methods(methods);

    if !entry.tos_safe || entry.control_plane_route.is_some() {
        desc = desc.with_metadata("tosSafe", json!(entry.tos_safe));
    }
    if let Some(route) = entry.control_plane_route {
        desc = desc.with_metadata("controlPlaneRoute", json!(route));
    }

    desc
}

/// Construct the default list of built-in [`ProviderPlugin`] registrations.
#[must_use]
pub fn builtin_plugins() -> Vec<Arc<dyn ProviderPlugin>> {
    primary::ENTRIES
        .iter()
        .chain(secondary::ENTRIES.iter())
        .map(|entry| -> Arc<dyn ProviderPlugin> {
            let desc = build_descriptor(entry);
            let mut plugin = DescriptorPlugin::new(desc);
            if entry.id == NOUS_PROVIDER_ID {
                plugin = plugin.with_overlay(Arc::new(super::traits::FnCatalogOverlay::new(
                    "builtin-frontier-and-nous",
                    apply_builtin_providers,
                )));
            }
            Arc::new(plugin)
        })
        .collect()
}
