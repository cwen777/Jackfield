use std::time::{Duration, Instant};

use relay_core::domain::{RequestOutcome, RequestRecord, RetryAttempt, TokenUsage, UsageSource};
use relay_core::store::Store;
use relay_core::usage::writer::{UsageWriter, WriterCfg};
use tempfile::tempdir;

fn sample_record(index: usize) -> RequestRecord {
    let started_at = 1_700_000_000_000 + index as i64 * 1_000;
    let mut record = RequestRecord::new(format!("usage-req-{index}"), started_at);
    record.provider_id = Some("provider-1".to_string());
    record.provider_name = Some("Provider 1".to_string());
    record.public_model = Some("model-a".to_string());
    record.upstream_model = Some("model-a-up".to_string());
    record.virtual_key_id = Some("vk-1".to_string());
    record.virtual_key_name = Some("Client".to_string());
    record.finished_at = Some(started_at + 120);
    record.total_latency_ms = Some(100 + index as i64);
    record.upstream_headers_ms = Some(20);
    record.ttft_ms = Some(30);
    record.http_status = Some(200);
    record.upstream_status = Some(200);
    record.outcome = RequestOutcome::Success;
    record.usage = TokenUsage {
        input_tokens: 10 + index as u64,
        output_tokens: 5 + (index as u64 % 3),
        cache_read_tokens: 2,
        cache_write_tokens: 1,
        reasoning_tokens: 3,
        estimated: false,
    };
    record.usage_source = UsageSource::Upstream;
    record.retry_chain = vec![RetryAttempt {
        attempt: 1,
        provider_id: "provider-1".to_string(),
        key_id: Some("key-1".to_string()),
        key_hint: "sk-***abcd".to_string(),
        status: Some(200),
        error_code: None,
        latency_ms: 55,
    }];
    record
}

#[tokio::test]
async fn batched_submit_flushes_150_records_with_matching_rollup() {
    let dir = tempdir().expect("tempdir");
    let store = Store::open(dir.path()).expect("open store");
    let (handle, task) = UsageWriter::spawn(
        store.clone(),
        WriterCfg {
            batch_size: 64,
            flush_interval_ms: 200,
            queue_capacity: 4096,
        },
    );

    let records: Vec<RequestRecord> = (0..150).map(sample_record).collect();
    let expected_input: i64 = records.iter().map(|r| r.usage.input_tokens as i64).sum();
    let expected_output: i64 = records.iter().map(|r| r.usage.output_tokens as i64).sum();
    for record in &records {
        handle.submit(record.clone());
    }
    handle.flush_and_wait().await;
    assert_eq!(handle.dropped(), 0);

    assert_eq!(store.count_requests().await.expect("count"), 150);
    let rollup = store.rollup_totals().await.expect("rollup totals");
    let requests = store.request_totals().await.expect("request totals");
    assert_eq!(rollup, requests);
    assert_eq!(rollup.request_count, 150);
    assert_eq!(rollup.success_count, 150);
    assert_eq!(rollup.input_tokens, expected_input);
    assert_eq!(rollup.output_tokens, expected_output);

    drop(handle);
    tokio::time::timeout(Duration::from_secs(2), task)
        .await
        .expect("writer exits")
        .expect("join writer");
}

#[tokio::test]
async fn single_submit_persists_within_500ms_without_flush() {
    let dir = tempdir().expect("tempdir");
    let store = Store::open(dir.path()).expect("open store");
    let (handle, task) = UsageWriter::spawn(store.clone(), WriterCfg::default());

    handle.submit(sample_record(1));
    let started = Instant::now();
    let mut persisted = false;
    while started.elapsed() < Duration::from_millis(500) {
        if store.count_requests().await.expect("count") == 1 {
            persisted = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(persisted, "single record must flush within 500ms");
    assert!(started.elapsed() <= Duration::from_millis(500));

    drop(handle);
    tokio::time::timeout(Duration::from_secs(2), task)
        .await
        .expect("writer exits")
        .expect("join writer");
}

#[tokio::test]
async fn full_queue_drops_without_blocking() {
    let (handle, _rx) = UsageWriter::paused(WriterCfg {
        batch_size: 64,
        flush_interval_ms: 200,
        queue_capacity: 2,
    });
    let started = Instant::now();
    handle.submit(sample_record(0));
    handle.submit(sample_record(1));
    handle.submit(sample_record(2));
    let elapsed = started.elapsed();
    assert_eq!(handle.dropped(), 1);
    assert!(
        elapsed < Duration::from_millis(10),
        "submit must not block: {elapsed:?}"
    );
    assert_eq!(handle.committed(), 0);
}

#[tokio::test]
async fn duplicate_id_is_idempotent_and_rollup_counted_once() {
    let dir = tempdir().expect("tempdir");
    let store = Store::open(dir.path()).expect("open store");
    let (handle, task) = UsageWriter::spawn(store.clone(), WriterCfg::default());
    let record = sample_record(7);
    handle.submit(record.clone());
    handle.submit(record.clone());
    handle.flush_and_wait().await;

    assert_eq!(store.count_requests().await.expect("count"), 1);
    let rollup = store.rollup_totals().await.expect("rollup totals");
    let requests = store.request_totals().await.expect("request totals");
    assert_eq!(rollup.request_count, 1);
    assert_eq!(requests.request_count, 1);
    assert_eq!(rollup.input_tokens, record.usage.input_tokens as i64);
    assert_eq!(rollup.output_tokens, record.usage.output_tokens as i64);
    assert_eq!(rollup, requests);

    drop(handle);
    tokio::time::timeout(Duration::from_secs(2), task)
        .await
        .expect("writer exits")
        .expect("join writer");
}

#[tokio::test]
async fn batch_updates_virtual_key_last_used_at_monotonically() {
    use relay_core::store::vkeys::NewVirtualKey;

    let dir = tempdir().expect("tempdir");
    let store = Store::open(dir.path()).expect("open store");
    let vkey = store
        .create_virtual_key(NewVirtualKey {
            name: "usage-client".to_string(),
            key_prefix: "rk-usage".to_string(),
            key_hash: "hash-usage".to_string(),
            key_hint: "rk-us***age".to_string(),
            enabled: true,
            expires_at: None,
            allowed_model_ids: Vec::new(),
            group_id: None,
            key_plaintext: None,
        })
        .await
        .expect("create vkey");
    let (handle, task) = UsageWriter::spawn(store.clone(), WriterCfg::default());

    let mut first = sample_record(1);
    first.id = "usage-dup".to_string();
    first.virtual_key_id = Some(vkey.id.clone());
    first.finished_at = Some(1_000);
    let mut earlier_same_batch = sample_record(2);
    earlier_same_batch.id = "usage-other".to_string();
    earlier_same_batch.virtual_key_id = Some(vkey.id.clone());
    earlier_same_batch.finished_at = Some(900);
    handle.submit(first.clone());
    handle.submit(earlier_same_batch);
    handle.flush_and_wait().await;
    assert_eq!(
        store
            .get_virtual_key(&vkey.id)
            .await
            .expect("get vkey")
            .expect("vkey exists")
            .last_used_at,
        Some(1_000)
    );

    // Duplicate request id is skipped for insertion but still advances last_used_at.
    let mut duplicate_later = first.clone();
    duplicate_later.finished_at = Some(5_000);
    handle.submit(duplicate_later);
    handle.flush_and_wait().await;
    assert_eq!(store.count_requests().await.expect("count"), 2);
    assert_eq!(
        store
            .get_virtual_key(&vkey.id)
            .await
            .expect("get vkey")
            .expect("vkey exists")
            .last_used_at,
        Some(5_000)
    );

    // Earlier completion time and records without a virtual key do not regress it.
    let mut earlier = sample_record(3);
    earlier.id = "usage-earlier".to_string();
    earlier.virtual_key_id = Some(vkey.id.clone());
    earlier.finished_at = Some(4_000);
    let mut no_vkey = sample_record(4);
    no_vkey.id = "usage-no-vkey".to_string();
    no_vkey.virtual_key_id = None;
    no_vkey.finished_at = Some(9_000);
    handle.submit(earlier);
    handle.submit(no_vkey);
    handle.flush_and_wait().await;
    assert_eq!(store.count_requests().await.expect("count"), 4);
    assert_eq!(
        store
            .get_virtual_key(&vkey.id)
            .await
            .expect("get vkey")
            .expect("vkey exists")
            .last_used_at,
        Some(5_000)
    );

    drop(handle);
    tokio::time::timeout(Duration::from_secs(2), task)
        .await
        .expect("writer exits")
        .expect("join writer");
}
