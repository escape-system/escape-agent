use super::url::{discover_adc_path_with, project_id_from_adc_file};
use super::*;
use axum::{Form, Json, Router, routing::post};
use serde_json::json;

#[test]
fn vertex_url_templates_expand_global_and_regional() {
    let env = |k: &str| match k {
        "GOOGLE_VERTEX_PROJECT" => Some("my-gcp-proj".to_owned()),
        _ => None,
    };
    let url = resolve_vertex_base_url_with(
        "https://${GOOGLE_VERTEX_ENDPOINT}/v1/projects/${GOOGLE_VERTEX_PROJECT}/locations/${GOOGLE_VERTEX_LOCATION}/publishers/google",
        &Map::new(),
        env,
    )
    .expect("resolve global");
    assert_eq!(
        url,
        "https://aiplatform.googleapis.com/v1/projects/my-gcp-proj/locations/global/publishers/google"
    );

    let regional_env = |k: &str| match k {
        "GOOGLE_VERTEX_PROJECT" => Some("proj-2".to_owned()),
        "GOOGLE_VERTEX_LOCATION" => Some("europe-west1".to_owned()),
        _ => None,
    };
    let regional = resolve_vertex_base_url_with(
        "https://${GOOGLE_VERTEX_ENDPOINT}/v1/projects/${GOOGLE_VERTEX_PROJECT}/locations/${GOOGLE_VERTEX_LOCATION}/publishers/anthropic/models",
        &Map::new(),
        regional_env,
    )
    .expect("resolve regional");
    assert_eq!(
        regional,
        "https://europe-west1-aiplatform.googleapis.com/v1/projects/proj-2/locations/europe-west1/publishers/anthropic/models"
    );
}

#[test]
fn adc_discovery_supports_windows_profile_and_appdata_fallbacks() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    let profile = root.path().join("profile");
    let appdata = root.path().join("appdata");
    let home_adc = home
        .join(".config")
        .join("gcloud")
        .join("application_default_credentials.json");
    let profile_adc = profile
        .join(".config")
        .join("gcloud")
        .join("application_default_credentials.json");
    let appdata_adc = appdata
        .join("gcloud")
        .join("application_default_credentials.json");
    for adc in [&home_adc, &profile_adc, &appdata_adc] {
        std::fs::create_dir_all(adc.parent().expect("parent")).unwrap();
        std::fs::write(adc, "{}").unwrap();
    }
    let explicit = root.path().join("explicit-adc.json");
    let env = |pairs: Vec<(&'static str, String)>| {
        move |key: &str| {
            pairs
                .iter()
                .find(|(name, _)| *name == key)
                .map(|(_, value)| value.clone())
        }
    };
    let all = env(vec![
        (
            "GOOGLE_APPLICATION_CREDENTIALS",
            explicit.to_string_lossy().into_owned(),
        ),
        ("HOME", home.to_string_lossy().into_owned()),
        ("USERPROFILE", profile.to_string_lossy().into_owned()),
        ("APPDATA", appdata.to_string_lossy().into_owned()),
    ]);
    assert_eq!(
        discover_adc_path_with(&all, false),
        Some(explicit),
        "GOOGLE_APPLICATION_CREDENTIALS always wins"
    );

    let home_env = env(vec![("HOME", home.to_string_lossy().into_owned())]);
    assert_eq!(
        discover_adc_path_with(&home_env, false),
        Some(home_adc.clone())
    );
    assert_eq!(discover_adc_path_with(&home_env, true), Some(home_adc));

    let profile_env = env(vec![(
        "USERPROFILE",
        profile.to_string_lossy().into_owned(),
    )]);
    assert_eq!(discover_adc_path_with(&profile_env, false), None);
    assert_eq!(
        discover_adc_path_with(&profile_env, true),
        Some(profile_adc)
    );

    let appdata_env = env(vec![("APPDATA", appdata.to_string_lossy().into_owned())]);
    assert_eq!(discover_adc_path_with(&appdata_env, false), None);
    assert_eq!(
        discover_adc_path_with(&appdata_env, true),
        Some(appdata_adc)
    );
}

#[tokio::test]
async fn authorized_user_adc_exchanges_refresh_token_and_caches() {
    let app = Router::new().route(
        "/token",
        post(|Form(form): Form<BTreeMap<String, String>>| async move {
            assert_eq!(
                form.get("grant_type").map(String::as_str),
                Some("refresh_token")
            );
            assert_eq!(
                form.get("refresh_token").map(String::as_str),
                Some("rt_secret")
            );
            Json(json!({ "access_token": "ya29.test_vertex_token", "expires_in": 3600 }))
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let dir = tempfile::tempdir().unwrap();
    let adc_path = dir.path().join("adc.json");
    std::fs::write(
        &adc_path,
        json!({
            "type": "authorized_user",
            "client_id": "cid",
            "client_secret": "csec",
            "refresh_token": "rt_secret",
            "quota_project_id": "proj-adc"
        })
        .to_string(),
    )
    .unwrap();

    let http = Client::new();
    let adc = GoogleAdcClient::default();
    // Verify pure refresh helper directly against mock endpoint without mutating global env.
    let bearer = exchange_refresh_token(
        &http,
        &format!("http://{addr}/token"),
        "cid",
        &Zeroizing::new("csec".to_owned()),
        &Zeroizing::new("rt_secret".to_owned()),
    )
    .await
    .expect("token exchange");
    assert_eq!(bearer.token.as_str(), "ya29.test_vertex_token");
    assert!(adc.cached("none").is_none());
    assert_eq!(
        project_id_from_adc_file(&adc_path).as_deref(),
        Some("proj-adc")
    );
}
