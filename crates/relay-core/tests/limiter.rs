use std::time::{Duration, Instant};

use relay_core::proxy::limiter::{Limiter, LimiterError};

#[tokio::test]
async fn global_limit_returns_busy_after_queue_timeout_and_recovers_on_release() {
    let limiter = Limiter::new();
    limiter.configure_global(10);
    let mut permits = Vec::new();
    for _ in 0..10 {
        permits.push(limiter.acquire("provider-a", 50).await.expect("permit"));
    }
    let started = Instant::now();
    let err = limiter
        .acquire("provider-a", 50)
        .await
        .expect_err("11th must be busy");
    assert_eq!(err, LimiterError::Busy);
    let elapsed = started.elapsed();
    assert!(
        elapsed >= Duration::from_millis(20),
        "queue wait should be honored, got {elapsed:?}"
    );
    assert!(
        elapsed < Duration::from_millis(500),
        "queue wait should time out promptly, got {elapsed:?}"
    );

    permits.pop();
    let recovered = limiter.acquire("provider-a", 50).await.expect("permit");
    drop(recovered);
}

#[tokio::test]
async fn per_provider_limit_is_independent_between_providers() {
    let limiter = Limiter::new();
    limiter.configure_global(100);
    limiter.configure_provider("provider-a", Some(2));
    limiter.configure_provider("provider-b", None);

    let a1 = limiter.acquire("provider-a", 20).await.expect("a1");
    let a2 = limiter.acquire("provider-a", 20).await.expect("a2");
    let err = limiter
        .acquire("provider-a", 20)
        .await
        .expect_err("third provider-a request is busy");
    assert_eq!(err, LimiterError::Busy);

    let b1 = limiter.acquire("provider-b", 20).await.expect("b1");
    let b2 = limiter.acquire("provider-b", 20).await.expect("b2");
    drop(b1);
    drop(b2);

    drop(a1);
    let a3 = limiter
        .acquire("provider-a", 20)
        .await
        .expect("a3 after release");
    drop(a3);
    drop(a2);
}

#[tokio::test]
async fn zero_queue_timeout_still_tries_immediately() {
    let limiter = Limiter::new();
    limiter.configure_global(1);
    let held = limiter.acquire("p", 0).await.expect("first permit");
    let err = limiter.acquire("p", 0).await.expect_err("busy");
    assert_eq!(err, LimiterError::Busy);
    drop(held);
    let again = limiter.acquire("p", 0).await.expect("released");
    drop(again);
}
