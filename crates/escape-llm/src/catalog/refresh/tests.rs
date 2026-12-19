use std::sync::Arc;

use serde_json::{Map, Value};

use super::super::{Activation, Catalog, CatalogCell, ModelInfo, Protocol, ProviderInfo};
use super::*;

pub(super) const BASE: &str = r#"{
  "known": {
    "id": "known",
    "name": "Known",
    "env": [],
    "models": {
      "existing": {
        "id": "existing",
        "type": "chat",
        "name": "Existing",
        "release_date": "2025-01-01",
        "modalities": {"input": ["text"], "output": ["text"]},
        "capabilities": {"tools": {"supported": true}},
        "limit": {"context": 1000, "output": 100},
        "cost": {"text": {"input": {"price": 1}, "output": {"price": 2}}},
        "api": {"chat-completions": {"base_url": "http://known.invalid/v1",
                 "sdk": {"aisdk": "@ai-sdk/openai-compatible"}}}
      }
    }
  }
}"#;

pub(super) const LIVE: &str = r#"{
  "known": {
    "id": "known",
    "name": "Known",
    "env": [],
    "npm": "@ai-sdk/openai-compatible",
    "api": "http://known.invalid/v1",
    "models": {
      "fresh": {
        "id": "fresh",
        "name": "Fresh",
        "release_date": "2026-11-16",
        "tool_call": true,
        "temperature": true,
        "cost": {"input": 0, "output": 0},
        "limit": {"context": 1048576, "output": 65536}
      }
    }
  }
}"#;

#[test]
fn replace_is_authoritative() {
    let cell = CatalogCell::new(Catalog::from_snapshot(BASE).unwrap());
    assert!(cell.current().resolve("known/existing").is_ok());

    let count = replace_live(&cell, LIVE).unwrap();
    assert_eq!(count, 1);

    assert!(cell.current().resolve("known/existing").is_err());
    assert!(cell.current().resolve("known/fresh").is_ok());
}

#[test]
fn a_live_rename_replaces_an_existing_model_in_place() {
    let cell = CatalogCell::new(Catalog::from_snapshot(BASE).unwrap());
    let renamed = r#"{
      "known": {
        "id": "known",
        "name": "Known",
        "env": [],
        "npm": "@ai-sdk/openai-compatible",
        "api": "http://known.invalid/v1",
        "models": {
          "existing": {
            "id": "existing",
            "name": "Existing 1214",
            "release_date": "2026-12-14",
            "tool_call": true,
            "temperature": true,
            "cost": {"input": 0, "output": 0},
            "limit": {"context": 2000, "output": 200}
          }
        }
      }
    }"#;

    replace_live(&cell, renamed).unwrap();

    let resolved = cell.current().resolve("known/existing").unwrap();
    assert_eq!(resolved.model.name, "Existing 1214");
    assert_eq!(resolved.model.limit.context, 2000);
}

#[test]
fn a_bad_body_leaves_the_catalog_untouched() {
    let cell = CatalogCell::new(Catalog::from_snapshot(BASE).unwrap());
    let before = cell.models().len();
    assert!(replace_live(&cell, "not json").is_err());
    assert_eq!(cell.models().len(), before);
    assert!(cell.current().resolve("known/existing").is_ok());
}

#[test]
fn a_tiny_publish_is_not_plausible() {
    let tiny = Catalog::from_snapshot(BASE).unwrap();
    assert!(!is_plausible(&tiny));
}

#[test]
fn cache_round_trips_and_missing_is_none() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(CACHE_FILE);
    assert!(read_cache(&path).is_none());
    write_cache(&path, LIVE).unwrap();
    assert_eq!(read_cache(&path).unwrap().unwrap(), LIVE);
    assert!(!path.with_extension("json.tmp").exists());
}

#[test]
fn cache_overwrite_replaces_an_existing_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(CACHE_FILE);
    write_cache(&path, "first body").unwrap();
    write_cache(&path, "second body").unwrap();
    assert_eq!(read_cache(&path).unwrap().unwrap(), "second body");
}

#[tokio::test]
async fn async_cache_overwrite_replaces_an_existing_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(CACHE_FILE);
    write_cache_async(&path, "first body").await.unwrap();
    write_cache_async(&path, "second body").await.unwrap();
    assert_eq!(read_cache(&path).unwrap().unwrap(), "second body");
}

fn resolve_data_dir(pairs: &[(&str, &str)], windows: bool) -> std::path::PathBuf {
    use std::collections::HashMap;
    use std::ffi::OsString;
    let map: HashMap<String, OsString> = pairs
        .iter()
        .map(|(key, value)| ((*key).to_owned(), OsString::from(value)))
        .collect();
    resolve_data_dir_with(
        |key| map.get(key).cloned(),
        std::path::Path::new("fallback-temp"),
        windows,
    )
}

#[test]
fn data_dir_unix_order_keeps_linux_behavior() {
    use std::path::Path;
    use std::path::PathBuf;
    assert_eq!(
        resolve_data_dir(
            &[
                ("ESCAPE_DATA_DIR", "/explicit"),
                ("XDG_DATA_HOME", "/xdg"),
                ("HOME", "/home/u"),
            ],
            false
        ),
        PathBuf::from("/explicit")
    );
    assert_eq!(
        resolve_data_dir(&[("XDG_DATA_HOME", "/xdg"), ("HOME", "/home/u")], false),
        PathBuf::from("/xdg").join("escape-agent")
    );
    assert_eq!(
        resolve_data_dir(&[("HOME", "/home/u")], false),
        PathBuf::from("/home/u")
            .join(".local")
            .join("share")
            .join("escape-agent")
    );
    assert_eq!(
        resolve_data_dir(
            &[
                ("ESCAPE_DATA_DIR", ""),
                ("LOCALAPPDATA", "/local"),
                ("USERPROFILE", "/profile"),
            ],
            false
        ),
        Path::new("fallback-temp").join("escape-agent")
    );
}

#[test]
fn data_dir_windows_order_puts_localappdata_before_userprofile() {
    use std::path::Path;
    use std::path::PathBuf;
    assert_eq!(
        resolve_data_dir(
            &[
                ("HOME", "/home"),
                ("LOCALAPPDATA", "/local"),
                ("USERPROFILE", "/profile"),
            ],
            true
        ),
        PathBuf::from("/home")
            .join(".local")
            .join("share")
            .join("escape-agent")
    );
    assert_eq!(
        resolve_data_dir(
            &[("LOCALAPPDATA", "/local"), ("USERPROFILE", "/profile")],
            true
        ),
        PathBuf::from("/local").join("escape-agent")
    );
    assert_eq!(
        resolve_data_dir(&[("USERPROFILE", "/profile")], true),
        PathBuf::from("/profile")
            .join(".local")
            .join("share")
            .join("escape-agent")
    );
    assert_eq!(
        resolve_data_dir(&[], true),
        Path::new("fallback-temp").join("escape-agent")
    );
}

#[test]
fn provider_model_list_keeps_route_cost_and_variants() {
    let body = r#"{
      "object": "list",
      "data": [
        {
          "id": "hy4-flash-free", "type": "chat", "name": "Hy4 flash Free",
          "canonical_id": "tencent/hy4-flash", "release_date": "2026-11-16",
          "modalities": {"input": ["text", "image/png"], "output": ["text"]},
          "capabilities": {
            "tools": {"supported": true},
            "reasoning": {"supported": true, "effort": ["none", "high"]}
          },
          "limit": {"context": 1048576, "output": 65536},
          "cost": {"text": {"input": {"price": 0, "cache": {"read": 0}},
                            "output": {"price": 0}}},
          "api": {"chat-completions": {
            "base_url": "https://opencode.ai/inference/go/openai/v1",
            "sdk": {"aisdk": "@ai-sdk/openai-compatible"}
          }}
        },
        {
          "id": "qwen4-max", "type": "chat", "name": "Qwen4 Max",
          "limit": {"context": 1000000, "output": 262144},
          "cost": {"text": {"input": {"price": 1.5}, "output": {"price": 4.5}}},
          "api": {"messages": {
            "base_url": "https://opencode.ai/inference/go/anthropic/v1",
            "sdk": {"aisdk": "@ai-sdk/anthropic"}
          }}
        },
        {"name": "missing id"},
        {"id": "no-route", "name": "No Route"}
      ]
    }"#;
    let models = parse_provider_models(body, "opencode-go").unwrap();
    assert_eq!(
        models.len(),
        2,
        "rows without ids or without a route are skipped"
    );
    let hy4 = models
        .iter()
        .find(|model| model.id == "hy4-flash-free")
        .expect("hy4-flash-free is published");
    assert_eq!(hy4.model_id, "hy4-flash-free");
    assert_eq!(hy4.provider_id, "opencode-go");
    assert_eq!(hy4.name, "Hy4 flash Free");
    assert_eq!(hy4.canonical.as_deref(), Some("tencent/hy4-flash"));
    assert_eq!(hy4.limit.context, 1_048_576);
    assert_eq!(hy4.limit.output, 65_536);
    assert!(hy4.capabilities.tools);
    assert_eq!(hy4.capabilities.input, vec!["text", "image"]);
    assert_eq!(hy4.cost[0].input, 0.0);
    assert_eq!(hy4.cost[0].output, 0.0);
    assert_eq!(
        hy4.variants
            .iter()
            .map(|variant| variant.id.as_str())
            .collect::<Vec<_>>(),
        vec!["none", "high"]
    );
    let qwen = models
        .iter()
        .find(|model| model.id == "qwen4-max")
        .expect("qwen4-max is published");
    assert_eq!(qwen.protocol, Protocol::AnthropicMessages);
    assert_eq!(qwen.cost[0].input, 1.5);
    assert_eq!(qwen.cost[0].output, 4.5);
}

#[test]
fn opencode_go_hungerg_free_exposes_max_effort() {
    let body = r#"{
      "object": "list",
      "data": [{
        "id": "hungerg-free", "type": "chat", "name": "HungerG Free",
        "capabilities": {
          "tools": {"supported": true},
          "reasoning": {"supported": true}
        },
        "limit": {"context": 1000000, "output": 65536},
        "api": {"chat-completions": {
          "base_url": "https://opencode.ai/inference/go/openai/v1",
          "sdk": {"aisdk": "@ai-sdk/openai-compatible"}
        }}
      }]
    }"#;
    let models = parse_provider_models(body, OPENCODE_GO_PROVIDER_ID).unwrap();
    assert_eq!(models.len(), 1);
    let hungerg = &models[0];
    assert_eq!(hungerg.id, "hungerg-free");
    assert_eq!(hungerg.protocol, Protocol::OpenAiChat);
    assert_eq!(hungerg.variants.len(), 1);
    assert_eq!(hungerg.variants[0].id, "max");
    assert_eq!(
        hungerg.variants[0]
            .settings
            .as_ref()
            .and_then(|settings| settings.get("reasoningEffort")),
        Some(&Value::String("max".to_owned()))
    );

    let mut catalog = Catalog::default();
    catalog.upsert_provider(ProviderInfo {
        id: OPENCODE_GO_PROVIDER_ID.to_owned(),
        canonical: None,
        name: OPENCODE_GO_PROVIDER_ID.to_owned(),
        activation: Activation::Auto,
        package: "@ai-sdk/openai-compatible".to_owned(),
        compatibility: None,
        settings: None,
        headers: None,
        body: None,
        env: Vec::new(),
    });
    apply_provider_models(&mut catalog, OPENCODE_GO_PROVIDER_ID, models);
    let resolved = catalog
        .resolve("opencode-go/hungerg-free#max")
        .expect("maximum HungerG effort resolves");
    assert_eq!(resolved.model_id(), "hungerg-free");
    assert_eq!(
        resolved.settings().get("reasoningEffort"),
        Some(&Value::String("max".to_owned()))
    );
}

#[test]
fn membership_prune_withdraws_only_unlisted_ids() {
    let mut catalog = Catalog::default();
    for id in ["kept-a", "kept-b", "dropped", "kept-c"] {
        catalog.upsert_provider_models(vec![ModelInfo::default_for("opencode-go", id)]);
    }
    catalog.upsert_provider_models(vec![ModelInfo::default_for("other", "untouched")]);

    let feed = feed_models(&["kept-a", "kept-b", "kept-c"]);
    let (upserted, removed) = apply_provider_models(&mut catalog, "opencode-go", feed);

    assert_eq!(upserted, 3);
    assert_eq!(removed, 1);
    assert!(catalog.model("opencode-go", "dropped").is_none());
    assert!(catalog.model("opencode-go", "kept-a").is_some());
    assert!(catalog.model("other", "untouched").is_some());
}

fn catalog_with_opencode_provider() -> Catalog {
    let mut catalog = Catalog::default();
    catalog.upsert_provider(ProviderInfo {
        id: OPENCODE_PROVIDER_ID.to_owned(),
        canonical: None,
        name: "OpenCode".to_owned(),
        activation: Activation::Auto,
        package: "@ai-sdk/openai".to_owned(),
        compatibility: None,
        settings: None,
        headers: None,
        body: None,
        env: Vec::new(),
    });
    catalog
}

fn bridged_feed_row() -> ModelInfo {
    let mut row = ModelInfo::default_for(OPENCODE_PROVIDER_ID, "muse-ember-1.1-free");
    row.name = "Muse Ember 1.1 Free".to_owned();
    row.protocol = Protocol::OpenAiResponses;
    row.capabilities.tools = true;
    row.kind = Some("chat".to_owned());
    let mut settings = Map::new();
    settings.insert(
        "baseURL".to_owned(),
        Value::String(OPENCODE_INFERENCE_BASE_URL.to_owned()),
    );
    row.settings = Some(Arc::new(settings));
    row
}

#[test]
fn feed_bridge_rehomes_the_listed_free_row_under_opencode_go() {
    let mut catalog = catalog_with_opencode_provider();
    catalog.upsert_provider_models(vec![bridged_feed_row()]);
    let feed = feed_models(&["muse-spark-1.2-contributor", "muse-spark-1.3-contributor"]);
    let (upserted, removed) = apply_provider_models(&mut catalog, OPENCODE_GO_PROVIDER_ID, feed);

    assert_eq!(upserted, 2);
    assert_eq!(removed, 0, "bridge ids join membership before the prune");
    let mirrored = catalog
        .model(OPENCODE_GO_PROVIDER_ID, "muse-ember-1.1-free")
        .expect("bridged row is served under opencode-go");
    assert_eq!(mirrored.protocol, Protocol::OpenAiResponses);
    assert_eq!(
        mirrored
            .settings
            .as_ref()
            .and_then(|settings| settings.get("baseURL")),
        Some(&Value::String(OPENCODE_GO_INFERENCE_BASE_URL.to_owned()))
    );
    let original = catalog
        .model(OPENCODE_PROVIDER_ID, "muse-ember-1.1-free")
        .expect("feed row stays under opencode");
    assert_eq!(
        original
            .settings
            .as_ref()
            .and_then(|settings| settings.get("baseURL")),
        Some(&Value::String(OPENCODE_INFERENCE_BASE_URL.to_owned()))
    );
}

#[test]
fn feed_bridge_never_rehomes_an_unlisted_paid_row() {
    let mut catalog = catalog_with_opencode_provider();
    let mut paid = bridged_feed_row();
    paid.id = "muse-ember-1.0".to_owned();
    paid.model_id = "muse-ember-1.0".to_owned();
    catalog.upsert_provider_models(vec![paid]);
    let feed = feed_models(&["muse-spark-1.2-contributor", "muse-spark-1.3-contributor"]);
    apply_provider_models(&mut catalog, OPENCODE_GO_PROVIDER_ID, feed);
    assert!(
        catalog
            .model(OPENCODE_GO_PROVIDER_ID, "muse-ember-1.0")
            .is_none(),
        "an unlisted feed row must never be pressed into OpenCode Go"
    );
}

#[test]
fn feed_bridge_rolls_back_when_the_list_is_truncated() {
    let mut catalog = catalog_with_opencode_provider();
    catalog.upsert_provider_models(vec![bridged_feed_row()]);
    for index in 0..10 {
        catalog.upsert_provider_models(vec![ModelInfo::default_for(
            OPENCODE_GO_PROVIDER_ID,
            &format!("go{index}"),
        )]);
    }
    let feed = feed_models(&["go0", "go1"]);
    let (upserted, removed) = apply_provider_models(&mut catalog, OPENCODE_GO_PROVIDER_ID, feed);
    assert_eq!(upserted, 2);
    assert_eq!(removed, 0);
    assert!(
        catalog
            .model(OPENCODE_GO_PROVIDER_ID, "muse-ember-1.1-free")
            .is_none(),
        "a rejected list must not create the bridged mirror"
    );
    assert!(catalog.model(OPENCODE_GO_PROVIDER_ID, "go9").is_some());
}

#[test]
fn a_truncated_provider_list_never_prunes() {
    let mut catalog = Catalog::default();
    for index in 0..10 {
        catalog.upsert_provider_models(vec![ModelInfo::default_for(
            "opencode-go",
            &format!("m{index}"),
        )]);
    }

    let feed = feed_models(&["m0", "m1"]);
    let (upserted, removed) = apply_provider_models(&mut catalog, "opencode-go", feed);

    assert_eq!(upserted, 2);
    assert_eq!(removed, 0);
    assert!(catalog.model("opencode-go", "m9").is_some());
}

#[test]
fn provider_list_plausibility_is_relative_to_what_is_served() {
    assert!(is_plausible_provider_list(5, 10), "half is enough");
    assert!(is_plausible_provider_list(10, 10));
    assert!(!is_plausible_provider_list(4, 10));
    assert!(is_plausible_provider_list(1, 0));
    assert!(!is_plausible_provider_list(0, 0));
}

fn feed_models(ids: &[&str]) -> Vec<ModelInfo> {
    ids.iter()
        .map(|id| ModelInfo::default_for("opencode-go", id))
        .collect()
}
