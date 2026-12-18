use std::collections::HashMap;
use std::sync::Arc;

use axum::http::{Method, StatusCode};
use escape_config::{ConfigService, LoadOptions};
use escape_plugin::{Plugin, PluginRegistry, RpcError, RpcNamespace, Tier};
use escape_server::router;
use serde_json::{Value, json};

use crate::support::{call, state};

#[tokio::test]
async fn plugin_inventory_without_config_is_empty() {
    let workspace = tempfile::tempdir().unwrap();
    let app = router(state(workspace.path()));
    let (status, value) = call(&app, Method::GET, "/api/plugin", None).await;
    assert_eq!(status, StatusCode::OK);
    let value = value.unwrap();
    assert_eq!(value["data"].as_array().unwrap().len(), 0);
    assert!(value["location"]["directory"].is_string());

    let (status, _) = call(&app, Method::POST, "/api/rpc/demo/method", None).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);

    let (status, value) = call(
        &app,
        Method::POST,
        "/api/plugin/check",
        Some(json!({"target": "demo"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(value.unwrap()["data"].as_array().unwrap().len(), 0);

    let (status, _) = call(&app, Method::GET, "/api/plugin/gui?id=demo", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = call(&app, Method::GET, "/api/plugin/gui", None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (status, _) = call(
        &app,
        Method::POST,
        "/api/plugin/update",
        Some(json!({"targets": ["some-package"]})),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    let (status, _) = call(
        &app,
        Method::POST,
        "/api/plugin/update",
        Some(json!({"targets": []})),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn configured_plugins_without_host_fail_closed() {
    let workspace = tempfile::tempdir().unwrap();
    std::fs::write(
        workspace.path().join("escape.json"),
        r#"{"plugins":["some-package"]}"#,
    )
    .unwrap();
    let home = workspace.path().to_string_lossy().into_owned();
    let mut env = HashMap::new();
    env.insert("HOME".to_owned(), home.clone());
    env.insert("USERPROFILE".to_owned(), home.clone());
    env.insert(
        "XDG_CONFIG_HOME".to_owned(),
        workspace.path().join("xdg").to_string_lossy().into_owned(),
    );
    env.insert("ESCAPE_CONFIG_CONTENT".to_owned(), " ".to_owned());
    let config = Arc::new(
        ConfigService::load(LoadOptions {
            directory: workspace.path().to_path_buf(),
            env,
        })
        .unwrap(),
    );
    let app = router(state(workspace.path()).with_config(config));

    let (status, value) = call(&app, Method::GET, "/api/plugin", None).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(value.unwrap()["message"], "plugin host not attached");

    let (status, _) = call(&app, Method::POST, "/api/rpc/demo/method", None).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);

    let (status, _) = call(&app, Method::POST, "/api/plugin/check", Some(json!({}))).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
}

struct DemoPlugin;

impl Plugin for DemoPlugin {
    fn id(&self) -> &'static str {
        "demo"
    }
}

struct DemoRpc;

impl Plugin for DemoRpc {
    fn id(&self) -> &'static str {
        "demo-rpc"
    }

    fn rpc(&self) -> Option<&dyn RpcNamespace> {
        Some(self)
    }
}

impl RpcNamespace for DemoRpc {
    fn namespace(&self) -> &'static str {
        "demo"
    }

    fn invoke(&self, method: &str, input: Value) -> Result<Value, RpcError> {
        match method {
            "echo" => Ok(input),
            "reject" => Err(RpcError::InvalidInput {
                message: "bad input".to_owned(),
            }),
            other => Err(RpcError::MethodNotFound {
                namespace: "demo".to_owned(),
                method: other.to_owned(),
            }),
        }
    }
}

#[tokio::test]
async fn attached_plugin_registry_lists_checks_and_guis() {
    let workspace = tempfile::tempdir().unwrap();
    let registry = Arc::new(PluginRegistry::new());
    registry.register(Tier::BuiltinPre, DemoPlugin);
    registry.register(Tier::Sdk, DemoRpc);
    let app = router(state(workspace.path()).with_plugins(registry));

    let (status, value) = call(&app, Method::GET, "/api/plugin", None).await;
    assert_eq!(status, StatusCode::OK);
    let rows = value.unwrap()["data"].as_array().unwrap().clone();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["id"], "demo");

    let (status, value) = call(
        &app,
        Method::POST,
        "/api/plugin/check",
        Some(json!({"target": "demo"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let rows = value.unwrap()["data"].as_array().unwrap().clone();
    assert_eq!(rows.len(), 1, "target filters the inventory");
    assert_eq!(rows[0]["id"], "demo");

    let (status, _) = call(&app, Method::GET, "/api/plugin/gui?id=demo", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn rpc_dispatch_maps_errors_and_returns_output() {
    let workspace = tempfile::tempdir().unwrap();
    let registry = Arc::new(PluginRegistry::new());
    registry.register(Tier::Sdk, DemoRpc);
    let app = router(state(workspace.path()).with_plugins(registry));

    let (status, value) = call(
        &app,
        Method::POST,
        "/api/rpc/demo/echo",
        Some(json!({"input": {"hello": "world"}})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(value.unwrap(), json!({"output": {"hello": "world"}}));

    let (status, value) = call(&app, Method::POST, "/api/rpc/demo/nope", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(value.unwrap()["type"], "rpc.method_not_found");

    let (status, value) = call(&app, Method::POST, "/api/rpc/unknown/echo", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(value.unwrap()["type"], "rpc.unavailable");

    let (status, value) = call(&app, Method::POST, "/api/rpc/demo/reject", None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(value.unwrap()["type"], "rpc.invalid_input");
}
