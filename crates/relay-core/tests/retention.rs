use std::path::Path;
use std::time::Duration;

use relay_core::domain::{RequestOutcome, RequestRecord, TokenUsage, UsageSource};
use relay_core::store::requests::RequestQuery;
use relay_core::store::Store;
use relay_core::usage::retention::{self, RetentionCfg, RETENTION_SETTING_KEY};
use serde_json::json;
use tempfile::tempdir;
use tokio_util::sync::CancellationToken;

const DAY_MS: i64 = 86_400_000;

fn record(id: &str, started_at: i64) -> RequestRecord {
    RequestRecord {
        id: id.to_string(),
        seq: 0,
        virtual_key_id: Some("vk-1".to_string()),
        virtual_key_name: Some("client".to_string()),
        provider_id: Some("provider-1".to_string()),
        provider_name: Some("provider".to_string()),
        model_id: Some("model-1".to_string()),
        public_model: Some("public-model".to_string()),
        upstream_model: Some("upstream-model".to_string()),
        endpoint: "/v1/chat/completions".to_string(),
        stream: false,
        started_at,
        finished_at: Some(started_at + 10),
        total_latency_ms: Some(10),
        upstream_headers_ms: Some(5),
        ttft_ms: Some(5),
        retry_count: 0,
        http_status: Some(200),
        upstream_status: Some(200),
        outcome: RequestOutcome::Success,
        error_code: None,
        error_message: None,
        retry_chain: Vec::new(),
        usage: TokenUsage::default(),
        usage_source: UsageSource::Upstream,
    }
}

fn rollup_row_count(db_path: &Path) -> i64 {
    let conn = rusqlite::Connection::open(db_path).expect("open db");
    conn.query_row("SELECT COUNT(*) FROM usage_rollup", [], |row| row.get(0))
        .expect("count rollup rows")
}

#[tokio::test]
async fn purge_deletes_only_requests_older_than_retention_and_keeps_rollups() {
    let dir = tempdir().expect("tempdir");
    let store = Store::open(dir.path()).expect("open store");
    let now = relay_core::now_ms();
    let old_started = now - 100 * DAY_MS;

    let mut records: Vec<RequestRecord> = (0..10)
        .map(|i| record(&format!("old-{i}"), old_started + i))
        .collect();
    records.extend((0..5).map(|i| record(&format!("new-{i}"), now - i)));
    let inserted = store
        .insert_request_batch(records)
        .await
        .expect("insert records");
    assert_eq!(inserted, 15);
    assert_eq!(store.count_requests().await.expect("count"), 15);
    let rollups_before = rollup_row_count(store.db_path());
    assert_eq!(rollups_before, 2);

    let deleted = store
        .purge_older_than(90)
        .await
        .expect("purge old requests");
    assert_eq!(deleted, 10);
    assert_eq!(store.count_requests().await.expect("count"), 5);
    assert_eq!(rollup_row_count(store.db_path()), rollups_before);
    assert_eq!(
        store
            .rollup_totals()
            .await
            .expect("rollup totals")
            .request_count,
        15
    );

    let remaining = store
        .list_requests(RequestQuery {
            limit: 200,
            ..RequestQuery::default()
        })
        .await
        .expect("list requests");
    assert_eq!(remaining.len(), 5);
    assert!(remaining.iter().all(|r| r.id.starts_with("new-")));
    assert!(remaining.iter().all(|r| r.started_at > now - 90 * DAY_MS));
}

#[tokio::test]
async fn retention_zero_deletes_nothing() {
    let dir = tempdir().expect("tempdir");
    let store = Store::open(dir.path()).expect("open store");
    let now = relay_core::now_ms();
    let old_started = now - 200 * DAY_MS;
    let records: Vec<RequestRecord> = (0..4)
        .map(|i| record(&format!("old-{i}"), old_started + i))
        .collect();
    store
        .insert_request_batch(records)
        .await
        .expect("insert records");
    assert_eq!(store.count_requests().await.expect("count"), 4);

    let deleted = store.purge_older_than(0).await.expect("purge disabled");
    assert_eq!(deleted, 0);
    assert_eq!(store.count_requests().await.expect("count"), 4);
}

#[tokio::test]
async fn purge_deletes_more_than_one_batch() {
    let dir = tempdir().expect("tempdir");
    let store = Store::open(dir.path()).expect("open store");
    let now = relay_core::now_ms();
    let old_started = now - 120 * DAY_MS;
    let records: Vec<RequestRecord> = (0..6000)
        .map(|i| record(&format!("old-{i}"), old_started + i))
        .collect();
    store
        .insert_request_batch(records)
        .await
        .expect("insert records");
    assert_eq!(store.count_requests().await.expect("count"), 6000);

    let deleted = store
        .purge_older_than(90)
        .await
        .expect("purge old requests");
    assert_eq!(deleted, 6000);
    assert_eq!(store.count_requests().await.expect("count"), 0);
    assert_eq!(
        store
            .rollup_totals()
            .await
            .expect("rollup totals")
            .request_count,
        6000
    );
}

#[tokio::test]
async fn run_once_uses_setting_and_zero_disables_cleanup() {
    let dir = tempdir().expect("tempdir");
    let store = Store::open(dir.path()).expect("open store");
    let now = relay_core::now_ms();
    let old_started = now - 100 * DAY_MS;
    store
        .insert_request_batch(vec![
            record("old-1", old_started),
            record("old-2", old_started + 1),
            record("new-1", now),
        ])
        .await
        .expect("insert records");

    store
        .set_setting(RETENTION_SETTING_KEY, &json!(0))
        .await
        .expect("set retention 0");
    assert_eq!(retention::run_once(&store).await.expect("run once"), 0);
    assert_eq!(store.count_requests().await.expect("count"), 3);

    store
        .set_setting(RETENTION_SETTING_KEY, &json!(90))
        .await
        .expect("set retention 90");
    assert_eq!(retention::run_once(&store).await.expect("run once"), 2);
    assert_eq!(store.count_requests().await.expect("count"), 1);
}

#[tokio::test]
async fn background_task_uses_default_retention_and_stops_on_cancel() {
    let dir = tempdir().expect("tempdir");
    let store = Store::open(dir.path()).expect("open store");
    let now = relay_core::now_ms();
    store
        .insert_request_batch(vec![
            record("old-1", now - 100 * DAY_MS),
            record("old-2", now - 101 * DAY_MS),
            record("new-1", now),
        ])
        .await
        .expect("insert records");

    let shutdown = CancellationToken::new();
    let task = retention::spawn(
        store.clone(),
        RetentionCfg {
            initial_delay: Duration::from_millis(0),
            interval: Duration::from_secs(3600),
        },
        shutdown.clone(),
    );

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        if store.count_requests().await.expect("count") == 1 {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "retention task did not purge old rows in time"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    shutdown.cancel();
    tokio::time::timeout(Duration::from_secs(2), task)
        .await
        .expect("retention task exits on cancel")
        .expect("retention task join");
}
