use super::{BudgetError, CostBudget, Limits, WINDOW_MS, WriteBudget, uc_to_usd};

#[test]
fn write_budget_allows_twenty_per_minute() {
    let mut budget = WriteBudget::from_limits(&Limits::default());
    for tick in 0..20 {
        assert!(budget.try_write(tick * 100).is_ok());
    }
    assert_eq!(
        budget.try_write(2_000),
        Err(BudgetError::RateLimited {
            max_per_minute: 20,
            retry_after_ms: 58_000,
        })
    );
}

#[test]
fn write_budget_admits_again_after_the_window_expires() {
    let mut budget = WriteBudget::new(2);
    assert!(budget.try_write(0).is_ok());
    assert!(budget.try_write(1_000).is_ok());
    assert!(matches!(
        budget.try_write(2_000),
        Err(BudgetError::RateLimited { .. })
    ));
    assert!(budget.try_write(WINDOW_MS - 1).is_err());
    assert!(budget.try_write(WINDOW_MS).is_ok());
}

#[test]
fn write_budget_is_per_sender() {
    let limits = Limits::default();
    let mut alice = WriteBudget::from_limits(&limits);
    let mut bob = WriteBudget::from_limits(&limits);
    for tick in 0..20 {
        assert!(alice.try_write(tick).is_ok());
    }
    assert!(alice.try_write(100).is_err());
    assert!(
        bob.try_write(100).is_ok(),
        "a second sender has its own window"
    );
}

#[test]
fn write_budget_honors_a_configured_limit() {
    let limits = Limits {
        max_writes_per_min: 2,
        ..Limits::default()
    };
    let mut budget = WriteBudget::from_limits(&limits);
    assert!(budget.try_write(0).is_ok());
    assert!(budget.try_write(0).is_ok());
    assert_eq!(
        budget.try_write(0),
        Err(BudgetError::RateLimited {
            max_per_minute: 2,
            retry_after_ms: 60_000,
        })
    );
}

#[test]
fn write_budget_zero_denies_every_write() {
    // A hard zero is total denial, not "unlimited": `max_writes_per_min: 0`
    // is the honest reading of a zero write allowance, and it stays denied
    // even after a window would have expired.
    let limits = Limits {
        max_writes_per_min: 0,
        ..Limits::default()
    };
    let mut budget = WriteBudget::from_limits(&limits);
    assert_eq!(
        budget.try_write(0),
        Err(BudgetError::RateLimited {
            max_per_minute: 0,
            retry_after_ms: 60_000,
        })
    );
    assert_eq!(
        budget.try_write(WINDOW_MS),
        Err(BudgetError::RateLimited {
            max_per_minute: 0,
            retry_after_ms: 60_000,
        })
    );
}

#[test]
fn spawn_budget_batch_is_atomic_on_session_and_rate_limits() {
    let mut budget = super::SpawnBudget::new(3, 5);
    assert!(budget.try_spawn_batch(4, 100).is_err());
    assert_eq!(budget.total(), 0);
    assert!(budget.try_spawn_batch(3, 100).is_ok());
    assert_eq!(budget.total(), 3);
}

#[test]
fn affine_cost_budget_reserves_splits_settles_and_reclaims_cleanly() {
    let mut parent = CostBudget::from_usd(1.00);
    assert_eq!(parent.remaining_uc(), 100_000);

    let res = parent.reserve(30_000).expect("reserve $0.30");
    assert_eq!(parent.remaining_uc(), 70_000);
    assert_eq!(res.reserved_uc(), 30_000);

    // Over-splitting past remaining uncommitted funds must fail cleanly.
    assert_eq!(
        parent.split(80_000),
        Err(BudgetError::CostExceeded {
            needed_uc: 80_000,
            remaining_uc: 70_000,
        })
    );

    let mut child = parent.split(40_000).expect("split $0.40");
    assert_eq!(parent.remaining_uc(), 30_000);
    assert_eq!(child.remaining_uc(), 40_000);

    // Child spends 10k uc out of 25k reservation, then returns remainder to parent.
    let child_res = child.reserve(25_000).expect("child reserve");
    child.settle(child_res, 10_000).expect("child settle");
    assert_eq!(child.remaining_uc(), 30_000);
    parent.reclaim(child);
    assert_eq!(parent.remaining_uc(), 60_000);

    // Parent settles with partial refund (spent 20k out of 30k).
    parent.settle(res, 20_000).expect("parent settle");
    assert_eq!(parent.remaining_uc(), 70_000);
    assert!((uc_to_usd(parent.remaining_uc()) - 0.70).abs() < 1e-9);
}
