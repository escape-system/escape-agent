
pub(crate) fn filtered_providers_json(
    state: &AppState,
    catalog: &Catalog,
    available: &BTreeSet<String>,
) -> Arc<Bytes> {
    let catalog_ptr = std::ptr::from_ref(catalog) as usize;
    let acp_provider = if available.contains(ACP_PROVIDER_ID)
        && let Some(acp) = state.antigravity_acp()
    {
        Some(acp.acp_provider_info())
    } else {
        None
    };
    {
        let guard = state
            .model_cache()
            .providers_data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(cached) = &*guard
            && cached.catalog_ptr == catalog_ptr
            && &cached.available == available
            && cached.acp_provider == acp_provider
        {
            return Arc::clone(&cached.json_array);
        }
    }
    let mut providers = catalog.providers();
    providers.retain(|provider| available.contains(&provider.id));
    if let Some(provider) = acp_provider.clone()
        && !providers
            .iter()
            .any(|existing| existing.id == ACP_PROVIDER_ID)
    {
        providers.push(provider);
    }
    let json_array = Arc::new(Bytes::from(
        serde_json::to_vec(&providers).unwrap_or_else(|_| b"[]".to_vec()),
    ));
    let mut guard = state
        .model_cache()
        .providers_data
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *guard = Some(CachedProvidersData {
        catalog_ptr,
        available: available.clone(),
        acp_provider,
        json_array: Arc::clone(&json_array),
    });
    json_array
}

pub(crate) fn location_envelope_response(location: &LocationRef, data_json: &[u8]) -> Response {
    let loc_bytes = serde_json::to_vec(location).unwrap_or_else(|_| b"{}".to_vec());
    let mut out = Vec::with_capacity(24 + loc_bytes.len() + data_json.len());
    out.extend_from_slice(br#"{"location":"#);
    out.extend_from_slice(&loc_bytes);
    out.extend_from_slice(br#","data":"#);
    out.extend_from_slice(data_json);
    out.push(b'}');
    let mut response = (StatusCode::OK, Body::from(out)).into_response();
    response
        .headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    response
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;

    use super::has_non_empty_env;

    #[test]
    fn empty_env_var_does_not_mark_provider_available() {
        let envs = vec!["EMPTY_KEY".to_owned(), "MISSING_KEY".to_owned()];
        assert!(!has_non_empty_env(&envs, |name| match name {
            "EMPTY_KEY" => Some(OsString::from("")),
            _ => None,
        }));
        assert!(has_non_empty_env(&envs, |name| match name {
            "MISSING_KEY" => Some(OsString::from("sk-live")),
            _ => None,
        }));
    }
}
