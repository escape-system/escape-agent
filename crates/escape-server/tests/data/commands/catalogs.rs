use axum::http::{Method, StatusCode};
use escape_server::router;
use serde_json::json;

use crate::support::{call, create_session, harness, session_id};

#[tokio::test]
async fn skill_command_and_reference_catalog_routes() {
    let harness = harness().await;
    let app = router(harness.state.clone());
    let sid = session_id(&create_session(&app, json!({})).await);

    let (status, body) = call(&app, Method::GET, "/api/skill", None).await;
    assert_eq!(status, StatusCode::OK);
    let body = body.unwrap();
    assert!(body["location"]["directory"].is_string());
    let skills = body["data"].as_array().unwrap();
    let demo = skills
        .iter()
        .find(|skill| skill["id"] == "demo")
        .expect("demo skill");
    assert_eq!(demo["name"], "Demo");
    assert_eq!(demo["description"], "demo skill");
    assert!(demo["content"].as_str().unwrap().contains("Do the demo"));
    assert!(demo.get("source").is_none());

    let (status, body) = call(&app, Method::GET, "/api/command", None).await;
    assert_eq!(status, StatusCode::OK);
    let commands = body.unwrap();
    let deploy = commands["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|command| command["name"] == "deploy")
        .expect("deploy command")
        .clone();
    assert_eq!(deploy["description"], "deploy things");
    assert!(deploy["template"].as_str().unwrap().contains("$ARGUMENTS"));
    assert!(deploy.get("agent").is_none());

    let (status, body) = call(&app, Method::GET, "/api/reference", None).await;
    assert_eq!(status, StatusCode::OK);
    let body = body.unwrap();
    assert!(body["location"]["directory"].is_string());
    assert!(body["data"].as_array().unwrap().is_empty());

    let (status, body) = call(
        &app,
        Method::POST,
        &format!("/api/session/{sid}/command"),
        Some(json!({"name": "deploy", "text": "prod"})),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(body.is_none());

    let (_, body) = call(
        &app,
        Method::GET,
        &format!("/api/session/{sid}/message?order=asc"),
        None,
    )
    .await;
    let messages = body.unwrap();
    assert!(messages["data"].as_array().unwrap().iter().any(|message| {
        message["text"]
            .as_str()
            .is_some_and(|text| text.contains("Deploy prod now."))
    }));
}

#[tokio::test]
async fn scoped_skills_and_commands_follow_directory() {
    let harness = harness().await;
    let app = router(harness.state.clone());

    let project_b = tempfile::tempdir().unwrap();
    let skill_dir = project_b.path().join(".escape-agent/skill/proj-b");
    std::fs::create_dir_all(&skill_dir).unwrap();
    std::fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: ProjB\ndescription: project B skill\n---\nSkill from B.\n",
    )
    .unwrap();
    let cmd_dir = project_b.path().join(".escape-agent/command");
    std::fs::create_dir_all(&cmd_dir).unwrap();
    std::fs::write(
        cmd_dir.join("architect-plan.md"),
        "---\ndescription: plan B\nagent: plan\n---\nPlan $ARGUMENTS.\n",
    )
    .unwrap();

    // Server root does not see project B's command/skill.
    let (_, body) = call(&app, Method::GET, "/api/command", None).await;
    assert!(
        body.unwrap()["data"]
            .as_array()
            .unwrap()
            .iter()
            .all(|c| c["name"] != "architect-plan")
    );

    // Scoped directory query sees project B's command and skill.
    let encoded_dir = project_b
        .path()
        .to_string_lossy()
        .replace('\\', "%5C")
        .replace(' ', "%20");
    let (_, body) = call(
        &app,
        Method::GET,
        &format!("/api/skill?location[directory]={encoded_dir}"),
        None,
    )
    .await;
    assert!(
        body.unwrap()["data"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["id"] == "proj-b")
    );
    let (_, body) = call(
        &app,
        Method::GET,
        &format!("/api/command?location[directory]={encoded_dir}"),
        None,
    )
    .await;
    assert!(
        body.unwrap()["data"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["name"] == "architect-plan")
    );
}

#[tokio::test]
async fn location_reload_invalidates_commands_and_command_agent_applies() {
    let harness = harness().await;
    let app = router(harness.state.clone());

    let project_b = tempfile::tempdir().unwrap();
    let skill_dir = project_b.path().join(".escape-agent/skill/proj-b");
    std::fs::create_dir_all(&skill_dir).unwrap();
    std::fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: ProjB\ndescription: project B skill\n---\nSkill from B.\n",
    )
    .unwrap();
    let cmd_dir = project_b.path().join(".escape-agent/command");
    std::fs::create_dir_all(&cmd_dir).unwrap();
    std::fs::write(
        cmd_dir.join("architect-plan.md"),
        "---\ndescription: plan B\nagent: plan\n---\nPlan $ARGUMENTS.\n",
    )
    .unwrap();

    // Populate command cache first, then add a command and reload.
    let encoded_dir = project_b
        .path()
        .to_string_lossy()
        .replace('\\', "%5C")
        .replace(' ', "%20");
    let _ = call(
        &app,
        Method::GET,
        &format!("/api/command?location[directory]={encoded_dir}"),
        None,
    )
    .await;
    std::fs::write(
        cmd_dir.join("hot-cmd.md"),
        "---\ndescription: added later\n---\nAdded $ARGUMENTS.\n",
    )
    .unwrap();
    let (status, _) = call(&app, Method::POST, "/api/location/reload", None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, body) = call(
        &app,
        Method::GET,
        &format!("/api/command?location[directory]={encoded_dir}"),
        None,
    )
    .await;
    assert!(
        body.unwrap()["data"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["name"] == "hot-cmd")
    );

    // Session in project B activates project B's skill & command and applies `agent: plan` -> `architect`.
    let sid_b = session_id(
        &create_session(
            &app,
            json!({ "location": { "directory": project_b.path().to_string_lossy() } }),
        )
        .await,
    );
    let (status, body) = call(
        &app,
        Method::POST,
        &format!("/api/experimental/session/{sid_b}/skill"),
        Some(json!({"id": "proj-b", "resume": false})),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body:?}");

    let (status, body) = call(
        &app,
        Method::POST,
        &format!("/api/session/{sid_b}/command"),
        Some(json!({"name": "architect-plan", "text": "migration"})),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body:?}");

    let (_, body) = call(&app, Method::GET, &format!("/api/session/{sid_b}"), None).await;
    assert_eq!(body.unwrap()["data"]["agent"], "architect");
}
