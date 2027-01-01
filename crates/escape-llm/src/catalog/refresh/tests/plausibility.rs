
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
