use std::collections::HashMap;

use escape_config::{ConfigService, LoadOptions};
use serde_json::json;

#[test]
fn catalog_from_config_applies_the_providers_overlay() {
    let config_dir = tempfile::tempdir().unwrap();
    std::fs::write(
        config_dir.path().join("escape.json"),
        json!({
            "providers": {
                "custom-provider": {
                    "name": "Custom Provider",
                    "package": "@ai-sdk/openai-compatible",
                    "models": {
                        "custom-model": {
                            "name": "Custom Model",
                            "type": "chat",
                            "limit": {"context": 4096, "output": 512}
                        }
                    }
                }
            }
        })
        .to_string(),
    )
    .unwrap();
    let home = config_dir.path().to_string_lossy().into_owned();
    let mut env = HashMap::new();
    env.insert("HOME".to_owned(), home.clone());
    env.insert("USERPROFILE".to_owned(), home.clone());
    env.insert(
        "XDG_CONFIG_HOME".to_owned(),
        config_dir.path().join("xdg").to_string_lossy().into_owned(),
    );
    // Shadow ambient inline config; whitespace is ignored by the loader.
    env.insert("ESCAPE_CONFIG_CONTENT".to_owned(), " ".to_owned());
    let config = ConfigService::load(LoadOptions {
        directory: config_dir.path().to_path_buf(),
        env,
    })
    .unwrap();

    let catalog = escape_server::catalog_from_config(&config).unwrap();
    let provider = catalog
        .provider("custom-provider")
        .expect("config-only provider exists");
    assert_eq!(provider.name, "Custom Provider");
    assert!(catalog.model("custom-provider", "custom-model").is_some());
    // The embedded snapshot is still present.
    assert!(catalog.providers().len() > 1);

    // Nous Research is registered natively with pricing and variants.
    let nous = catalog.provider("nous").expect("builtin nous provider");
    assert_eq!(nous.name, "Nous Research");
    assert_eq!(nous.env, vec!["NOUS_API_KEY".to_owned()]);
    let gemini = catalog
        .resolve("nous/google/gemini-4-hydrogen")
        .expect("builtin nous model resolves");
    assert!(!gemini.model.cost.is_empty());
    assert!((gemini.model.cost[0].input - 1.5).abs() < 1e-6);
}
