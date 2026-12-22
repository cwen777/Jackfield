use rand::rngs::StdRng;
use rand::SeedableRng;
use relay_core::config::{KeyCfg, KeyRuntime, ProviderCfg};
use relay_core::domain::KeyStrategy;
use relay_core::proxy::key_select::{mark_auth_failure, mark_success, select_key};

fn key(id: &str, weight: i64) -> KeyCfg {
    KeyCfg {
        id: id.to_string(),
        key_hint: format!("sk-***{id}"),
        weight,
        enabled: true,
        cooldown_until: 0,
        last_error_code: None,
    }
}

fn provider(strategy: KeyStrategy, keys: Vec<KeyCfg>) -> ProviderCfg {
    ProviderCfg {
        id: "provider-1".to_string(),
        name: "Provider 1".to_string(),
        base_url: "http://127.0.0.1:9/v1".to_string(),
        enabled: true,
        key_strategy: strategy,
        timeout_ms: 60_000,
        max_retries: 2,
        max_concurrency: None,
        proxy_mode: relay_core::domain::ProxyMode::Direct,
        proxy_url: None,
        proxy_username: None,
        proxy_password: relay_core::config::ProxyPassword::default(),
        keys,
    }
}

#[test]
fn round_robin_cycles_through_keys() {
    let runtime = KeyRuntime::new();
    let cfg = provider(
        KeyStrategy::RoundRobin,
        vec![key("k1", 1), key("k2", 1), key("k3", 1)],
    );
    let mut rng = StdRng::seed_from_u64(1);
    let selected: Vec<String> = (0..6)
        .map(|_| select_key(&cfg, &runtime, &mut rng, 1_000).expect("key selected"))
        .collect();
    assert_eq!(selected, vec!["k1", "k2", "k3", "k1", "k2", "k3"]);
    for id in ["k1", "k2", "k3"] {
        assert_eq!(selected.iter().filter(|s| s.as_str() == id).count(), 2);
    }
}

#[test]
fn weighted_selection_is_deterministic_for_fixed_seed() {
    let runtime = KeyRuntime::new();
    let cfg = provider(KeyStrategy::Weighted, vec![key("k1", 1), key("k2", 3)]);
    let mut rng = StdRng::seed_from_u64(42);
    let mut count_k1 = 0usize;
    let mut count_k2 = 0usize;
    for _ in 0..400 {
        match select_key(&cfg, &runtime, &mut rng, 1_000).expect("selected") {
            id if id == "k1" => count_k1 += 1,
            id if id == "k2" => count_k2 += 1,
            other => panic!("unexpected key {other}"),
        }
    }
    assert_eq!(count_k1 + count_k2, 400);
    assert_eq!((count_k1, count_k2), (EXPECTED_K1, EXPECTED_K2));
}

const EXPECTED_K1: usize = 105;
const EXPECTED_K2: usize = 295;

#[test]
fn failover_picks_first_available_in_config_order() {
    let runtime = KeyRuntime::new();
    let cfg = provider(
        KeyStrategy::Failover,
        vec![key("k1", 1), key("k2", 1), key("k3", 1)],
    );
    let mut rng = StdRng::seed_from_u64(7);
    for _ in 0..3 {
        assert_eq!(
            select_key(&cfg, &runtime, &mut rng, 1_000).as_deref(),
            Some("k1")
        );
    }
    mark_auth_failure(&runtime, "k1", 401, 1_000);
    assert_eq!(
        select_key(&cfg, &runtime, &mut rng, 1_001).as_deref(),
        Some("k2")
    );
    mark_auth_failure(&runtime, "k2", 403, 1_000);
    assert_eq!(
        select_key(&cfg, &runtime, &mut rng, 1_001).as_deref(),
        Some("k3")
    );
    mark_auth_failure(&runtime, "k3", 401, 1_000);
    assert_eq!(select_key(&cfg, &runtime, &mut rng, 1_001), None);
}

#[test]
fn cooldown_blocks_key_for_60s_then_allows_again() {
    let runtime = KeyRuntime::new();
    let cfg = provider(KeyStrategy::RoundRobin, vec![key("k1", 1), key("k2", 1)]);
    let mut rng = StdRng::seed_from_u64(9);
    let now = 10_000;
    mark_auth_failure(&runtime, "k1", 401, now);
    let health = runtime.health("k1");
    assert_eq!(health.cooldown_until, now + 60_000);
    assert_eq!(health.last_error_code, Some(401));

    for offset in [0, 1, 59_999] {
        for _ in 0..4 {
            assert_eq!(
                select_key(&cfg, &runtime, &mut rng, now + offset).as_deref(),
                Some("k2")
            );
        }
    }
    let picked = select_key(&cfg, &runtime, &mut rng, now + 61_000).expect("some key");
    assert!(picked == "k1" || picked == "k2");

    // Round robin over the eligible set should include k1 once cooldown expires.
    let mut seen_k1 = picked == "k1";
    for _ in 0..3 {
        if select_key(&cfg, &runtime, &mut rng, now + 61_000).as_deref() == Some("k1") {
            seen_k1 = true;
        }
    }
    assert!(seen_k1, "k1 must become selectable after cooldown expires");

    mark_auth_failure(&runtime, "k2", 403, now + 1_000);
    mark_success(&runtime, "k2");
    assert_eq!(runtime.health("k2").cooldown_until, now + 61_000);
    assert_eq!(runtime.health("k2").last_error_code, Some(403));

    runtime.reset_cooldown("k1");
    assert_eq!(runtime.health("k1").cooldown_until, 0);
}

#[test]
fn all_keys_in_cooldown_returns_none() {
    let runtime = KeyRuntime::new();
    let cfg = provider(KeyStrategy::Weighted, vec![key("k1", 1), key("k2", 2)]);
    let mut rng = StdRng::seed_from_u64(11);
    mark_auth_failure(&runtime, "k1", 401, 5_000);
    mark_auth_failure(&runtime, "k2", 403, 5_000);
    assert_eq!(select_key(&cfg, &runtime, &mut rng, 5_001), None);
    assert_eq!(select_key(&cfg, &runtime, &mut rng, 64_999), None);
    assert!(select_key(&cfg, &runtime, &mut rng, 65_000).is_some());
}
