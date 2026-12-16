use tempfile::TempDir;

use crate::scribe::attach::digest_reference;

use super::support::{config_at, resolved_reference};

/// The Models tab owns the scribe: `models.chains.scribe` is the first
/// candidate and beats every legacy digest key.
#[test]
fn models_chains_scribe_beats_every_legacy_key() {
    let root = TempDir::new().expect("tempdir");
    let config = config_at(
        root.path(),
        r#"{
          "models": {"chains": {"scribe": ["test/beta"]}},
          "subagents": {"digest_model": "test/alpha"},
          "observer": {"digest_model": "test/alpha", "model": "test/alpha"}
        }"#,
    );
    assert_eq!(resolved_reference(&config).as_deref(), Some("test/beta"));
}

/// With no `models.chains.scribe`, the global `models.chain` is next.
#[test]
fn models_chain_is_used_when_the_scribe_chain_is_absent() {
    let root = TempDir::new().expect("tempdir");
    let config = config_at(
        root.path(),
        r#"{
          "models": {"chain": ["test/beta"]},
          "subagents": {"digest_model": "test/alpha"}
        }"#,
    );
    assert_eq!(resolved_reference(&config).as_deref(), Some("test/beta"));
}

/// An empty scribe chain falls through to the legacy keys instead of
/// disabling the scribe: an absent `models` section must not change
/// behavior.
#[test]
fn an_empty_models_section_keeps_the_legacy_precedence() {
    let root = TempDir::new().expect("tempdir");
    let config = config_at(
        root.path(),
        r#"{
          "models": {"chains": {"scribe": []}},
          "subagents": {"digest_model": "test/alpha"}
        }"#,
    );
    assert_eq!(resolved_reference(&config).as_deref(), Some("test/alpha"));
}

#[test]
fn subagents_digest_model_wins() {
    let root = TempDir::new().expect("tempdir");
    let config = config_at(
        root.path(),
        r#"{
          "subagents": {"digest_model": "test/beta"},
          "observer": {"digest_model": "test/alpha", "model": "test/alpha"}
        }"#,
    );
    assert_eq!(resolved_reference(&config).as_deref(), Some("test/beta"));
}

#[test]
fn observer_digest_model_beats_observer_model() {
    let root = TempDir::new().expect("tempdir");
    let config = config_at(
        root.path(),
        r#"{"observer": {"digest_model": "test/beta", "model": "test/alpha"}}"#,
    );
    assert_eq!(resolved_reference(&config).as_deref(), Some("test/beta"));
}

#[test]
fn observer_model_is_the_last_fallback() {
    let root = TempDir::new().expect("tempdir");
    let config = config_at(root.path(), r#"{"observer": {"model": "test/alpha"}}"#);
    assert_eq!(resolved_reference(&config).as_deref(), Some("test/alpha"));
}

#[test]
fn null_digest_model_falls_through_to_observer_model() {
    let root = TempDir::new().expect("tempdir");
    let config = config_at(
        root.path(),
        r#"{"observer": {"digest_model": null, "model": "test/alpha"}}"#,
    );
    assert_eq!(resolved_reference(&config).as_deref(), Some("test/alpha"));
}

#[test]
fn empty_digest_model_falls_through_to_observer_model() {
    let root = TempDir::new().expect("tempdir");
    let config = config_at(
        root.path(),
        r#"{"subagents": {"digest_model": ""}, "observer": {"model": "test/alpha"}}"#,
    );
    assert_eq!(resolved_reference(&config).as_deref(), Some("test/alpha"));
}

#[test]
fn no_reference_means_no_scribe() {
    let root = TempDir::new().expect("tempdir");
    let config = config_at(root.path(), r#"{"observer": {"enabled": true}}"#);
    assert!(digest_reference(&config).is_none());
}
