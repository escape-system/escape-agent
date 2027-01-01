
#[test]
fn quota_evaluate_matches_reserve_and_request_boundaries() {
    let usage = |cost: f64, requests: i64| {
        vec![escape_store::ModelUsageRow {
            provider_id: "test".to_owned(),
            model_id: "alpha".to_owned(),
            requests,
            tokens_in: 1,
            tokens_out: 1,
            tokens_reasoning: 0,
            cost,
        }]
    };

    // reserve_percent = 0, max_cost_usd = 0.0 -> immediately limited at 0 spend.
    let zero_cost = QuotaPolicy {
        reserve_percent: 0,
        window_hours: 5,
        default: ModelBudget {
            max_cost_usd: Some(0.0),
            max_requests: None,
        },
        models: BTreeMap::new(),
    };
    let s = zero_cost.evaluate("test/alpha", &[]).expect("state");
    assert!(s.over_cost && s.limited);
    assert_eq!(s.remaining_percent, Some(0.0));

    // reserve_percent = 100 -> spend nothing.
    let full_reserve = QuotaPolicy {
        reserve_percent: 100,
        window_hours: 5,
        default: ModelBudget {
            max_cost_usd: Some(10.0),
            max_requests: Some(10),
        },
        models: BTreeMap::new(),
    };
    let s = full_reserve.evaluate("test/alpha", &[]).expect("state");
    assert!(s.over_cost && s.over_requests && s.limited);
    assert_eq!(s.remaining_percent, Some(0.0));
    assert_eq!(s.remaining_requests, Some(0));

    // reserve_percent = 10, max_requests = 3 -> div_ceil(270, 100) = 3 usable.
    let req_three = QuotaPolicy {
        reserve_percent: 10,
        window_hours: 5,
        default: ModelBudget {
            max_cost_usd: None,
            max_requests: Some(3),
        },
        models: BTreeMap::new(),
    };
    let below = req_three
        .evaluate("test/alpha", &usage(0.0, 2))
        .expect("below");
    assert!(!below.over_requests && !below.limited);
    assert_eq!(below.remaining_requests, Some(1));
    let at = req_three
        .evaluate("test/alpha", &usage(0.0, 3))
        .expect("at");
    assert!(at.over_requests && at.limited);
    assert_eq!(at.remaining_requests, Some(0));
    assert_eq!(at.remaining_percent, Some(0.0));

    // reserve_percent = 10, max_requests = 10 -> usable = 9.
    let req_ten = QuotaPolicy {
        reserve_percent: 10,
        window_hours: 5,
        default: ModelBudget {
            max_cost_usd: None,
            max_requests: Some(10),
        },
        models: BTreeMap::new(),
    };
    let below = req_ten
        .evaluate("test/alpha", &usage(0.0, 8))
        .expect("below 9");
    assert!(!below.limited);
    assert_eq!(below.remaining_requests, Some(1));
    let at = req_ten
        .evaluate("test/alpha", &usage(0.0, 9))
        .expect("at 9");
    assert!(at.over_requests && at.limited);
    assert_eq!(at.remaining_requests, Some(0));

    // reserve_percent = 0, max_requests = 0 -> immediately exhausted.
    let req_zero = QuotaPolicy {
        reserve_percent: 0,
        window_hours: 5,
        default: ModelBudget {
            max_cost_usd: None,
            max_requests: Some(0),
        },
        models: BTreeMap::new(),
    };
    let s = req_zero.evaluate("test/alpha", &[]).expect("zero");
    assert!(s.over_requests && s.limited);
    assert_eq!(s.remaining_requests, Some(0));
    assert_eq!(s.remaining_percent, Some(0.0));
}
