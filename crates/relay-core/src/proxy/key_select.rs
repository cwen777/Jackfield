use rand::Rng;

use crate::config::{KeyCfg, KeyRuntime, ProviderCfg};

/// Pick an upstream key for one attempt.
///
/// Filters disabled keys and keys whose in-memory cooldown has not expired,
/// then applies the provider's configured strategy. Returns `None` when no
/// key is currently usable.
pub fn select_key(
    provider: &ProviderCfg,
    runtime: &KeyRuntime,
    rng: &mut impl Rng,
    now_ms: i64,
) -> Option<String> {
    let available: Vec<&KeyCfg> = provider
        .keys
        .iter()
        .filter(|key| key.enabled && runtime.health(&key.id).cooldown_until <= now_ms)
        .collect();
    if available.is_empty() {
        return None;
    }
    match provider.key_strategy {
        crate::domain::KeyStrategy::RoundRobin => {
            let index = runtime.next_cursor(available.len());
            Some(available[index].id.clone())
        }
        crate::domain::KeyStrategy::Weighted => {
            let total: u64 = available
                .iter()
                .map(|key| u64::try_from(key.weight.max(1)).unwrap_or(1))
                .sum();
            let mut pick = rng.random_range(0..total);
            for key in &available {
                let weight = u64::try_from(key.weight.max(1)).unwrap_or(1);
                if pick < weight {
                    return Some(key.id.clone());
                }
                pick -= weight;
            }
            available.last().map(|key| key.id.clone())
        }
        crate::domain::KeyStrategy::Failover => Some(available[0].id.clone()),
    }
}

/// Put a key into the fixed 60 second auth-failure cooldown.
pub fn mark_auth_failure(runtime: &KeyRuntime, key_id: &str, status: u16, now_ms: i64) {
    runtime.mark_auth_failure(key_id, status, now_ms);
}

/// Record a successful use of a key without clearing other keys' cooldowns.
pub fn mark_success(runtime: &KeyRuntime, key_id: &str) {
    runtime.mark_success(key_id);
}
