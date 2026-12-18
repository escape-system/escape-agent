use escape_jobs::JobConfig;
use serde_json::json;

use super::config::job_config_from_value;

#[test]
fn job_config_defaults_and_flat_or_typed_shapes() {
    assert_eq!(job_config_from_value(None), JobConfig::default());
    let flat = job_config_from_value(Some(&json!({
        "cargo": 2,
        "gpu": 1,
        "default": 3,
        "max_queue": 9,
    })));
    assert_eq!(flat.concurrency_for("cargo:workspace"), 2);
    assert_eq!(flat.concurrency_for("node:workspace"), 1);
    assert_eq!(flat.default_concurrency, 3);
    assert_eq!(flat.max_queue, 9);

    let typed = job_config_from_value(Some(&json!({
        "lanes": { "gpu": 2 },
        "default_concurrency": 5,
        "max_queue": 7,
    })));
    assert_eq!(typed.lanes.get("gpu"), Some(&2));
    assert_eq!(typed.default_concurrency, 5);
    assert_eq!(typed.max_queue, 7);
}
