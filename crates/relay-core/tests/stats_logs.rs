use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use relay_core::admin::logs::LogsQuery;
use relay_core::admin::stats::{BreakdownRow, OverviewPoint};
use relay_core::admin::AdminService;
use relay_core::domain::{KeyStrategy, RequestOutcome, RequestRecord, TokenUsage, UsageSource};
use relay_core::secrets::redact;
use relay_core::secrets::{sha256_hex, MemorySecretBox};
use relay_core::store::providers::{NewModel, NewProvider, NewProviderKey};
use relay_core::store::vkeys::NewVirtualKey;
use relay_core::{CoreConfig, RelayCore};
use relay_mock::{Action, MockServer, Script};
use rusqlite::Connection;
use serde_json::{json, Value};
use tempfile::TempDir;

fn chat_action(status: u16, body: Value) -> Action {
    Action::ChatNonStream {
        status,
        body,
        delay_ms: None,
        headers: HashMap::new(),
    }
}

fn error_body(message: &str) -> Value {
    json!({"error": {"message": message, "type": "invalid_request_error", "code": "x"}})
}

fn usage_body(prompt: i64, completion: i64, cached: i64, reasoning: i64) -> Value {
    json!({
        "id": "chatcmpl-stats",
        "object": "chat.completion",
        "choices": [{
            "index": 0,
            "message": {"role": "assistant", "content": "ok"},
            "finish_reason": "stop"
        }],
        "usage": {
            "prompt_tokens": prompt,
            "completion_tokens": completion,
            "total_tokens": prompt + completion,
            "prompt_tokens_details": {"cached_tokens": cached},
            "completion_tokens_details": {"reasoning_tokens": reasoning}
        }
    })
}

async fn create_provider(core: &Arc<RelayCore>, name: &str, base_url: &str, key: &str) -> String {
    let sealed = core.seal_provider_key(key).expect("seal");
    let (provider, _) = core
        .store()
        .create_provider_with_keys(
            NewProvider {
                name: name.to_string(),
                base_url: base_url.to_string(),
                enabled: true,
                key_strategy: KeyStrategy::RoundRobin,
                timeout_ms: 5000,
                max_retries: 0,
                max_concurrency: None,
                proxy_mode: relay_core::domain::ProxyMode::Direct,
                proxy_url: None,
                proxy_username: None,
                proxy_password_sealed: None,
            },
            vec![NewProviderKey {
                label: "primary".to_string(),
                sealed_key: sealed,
                key_hint: redact::hint(key),
                weight: 1,
                enabled: true,
            }],
        )
        .await
        .expect("create provider");
    provider.id
}

async fn create_model(
    core: &Arc<RelayCore>,
    public_name: &str,
    provider_id: &str,
    upstream_name: &str,
) -> String {
    core.store()
        .create_model(NewModel {
            public_name: public_name.to_string(),
            provider_id: provider_id.to_string(),
            upstream_name: upstream_name.to_string(),
            enabled: true,
            context_window: None,
            max_output_tokens: None,
            input_modalities: None,
            output_modalities: None,
            capabilities: None,
            pricing: None,
            source: Default::default(),
            discovered_meta: None,
        })
        .await
        .expect("create model")
        .id
}

struct Seeded {
    dir: TempDir,
    core: Arc<RelayCore>,
    admin: AdminService,
    provider_a: String,
    provider_b: String,
    vkey1_id: String,
    vkey2_id: String,
    base: i64,
    to: i64,
}

async fn seed_twenty() -> Seeded {
    let mut actions_a = Vec::new();
    for index in 0..10 {
        if index % 2 == 0 {
            actions_a.push(chat_action(
                200,
                usage_body(10 + index, 5 + index, 1 + index % 3, 1 + index % 2),
            ));
        } else {
            actions_a.push(chat_action(400, error_body("bad parameter")));
        }
    }
    let mut actions_b = Vec::new();
    for index in 0..10 {
        if index % 2 == 0 {
            actions_b.push(chat_action(
                200,
                usage_body(20 + index, 10 + index, 2 + index % 2, index % 3),
            ));
        } else {
            actions_b.push(chat_action(429, error_body("slow down")));
        }
    }
    let mock_a = MockServer::start(Script::new(actions_a));
    let mock_b = MockServer::start(Script::new(actions_b));

    let dir = tempfile::tempdir().expect("tempdir");
    let mut cfg = CoreConfig::new(dir.path(), Arc::new(MemorySecretBox::new()));
    cfg.test_hooks.retry_base_delay_ms = Some(0);
    let core = Arc::new(RelayCore::open(cfg).await.expect("open core"));
    let admin = AdminService::new(core.clone());

    let provider_a = create_provider(
        &core,
        "provider-a",
        &format!("{}/v1", mock_a.base_url),
        "sk-stats-upstream-a-1234",
    )
    .await;
    let provider_b = create_provider(
        &core,
        "provider-b",
        &format!("{}/v1", mock_b.base_url),
        "sk-stats-upstream-b-5678",
    )
    .await;
    let model_a = create_model(&core, "model-a", &provider_a, "upstream-a").await;
    let model_b = create_model(&core, "model-b", &provider_b, "upstream-b").await;

    let make_vkey = |name: String, allowed: Vec<String>| {
        let plaintext = format!("rk-{}", uuid::Uuid::new_v4().simple());
        let core = core.clone();
        async move {
            let vkey = core
                .store()
                .create_virtual_key(NewVirtualKey {
                    name,
                    key_prefix: plaintext[..11].to_string(),
                    key_hash: sha256_hex(&plaintext),
                    key_hint: redact::hint(&plaintext),
                    enabled: true,
                    expires_at: None,
                    allowed_model_ids: allowed,
                    group_id: None,
                    key_plaintext: None,
                })
                .await
                .expect("create vkey");
            (plaintext, vkey.id)
        }
    };
    let (vkey1, vkey1_id) = make_vkey(
        "client-one".to_string(),
        vec![model_a.clone(), model_b.clone()],
    )
    .await;
    let (vkey2, vkey2_id) = make_vkey("client-two".to_string(), vec![model_a.clone()]).await;
    core.reload_config().await.expect("reload");

    let base = (relay_core::now_ms() / 60_000) * 60_000 - 3 * 60_000;
    let to = base + 3 * 60_000 - 1;
    for index in 0..20 {
        let (model, vkey) = if index % 2 == 0 {
            let key = if index % 4 == 0 { &vkey2 } else { &vkey1 };
            ("model-a", key)
        } else {
            ("model-b", &vkey1)
        };
        let started_at = base + (index % 3) as i64 * 60_000 + 1_000 + index as i64 * 10;
        let body = json!({
            "model": model,
            "messages": [{"role": "user", "content": format!("hello {index}")}]
        });
        let auth = format!("Bearer {vkey}");
        let bytes = serde_json::to_vec(&body).expect("body");
        let response = core
            .proxy()
            .execute_chat(
                &format!("req-stats-{index}"),
                started_at,
                Some(&auth),
                &bytes,
            )
            .await;
        let _ = response;
    }
    core.flush_usage().await;
    assert_eq!(core.store().count_requests().await.expect("count"), 20);
    Seeded {
        dir,
        core,
        admin,
        provider_a,
        provider_b,
        vkey1_id,
        vkey2_id,
        base,
        to,
    }
}

#[derive(Debug, PartialEq)]
struct ExpectedAgg {
    request_count: i64,
    success_count: i64,
    error_count: i64,
    input_tokens: i64,
    output_tokens: i64,
    cache_read_tokens: i64,
    cache_write_tokens: i64,
    reasoning_tokens: i64,
    estimated_count: i64,
    retry_total: i64,
    latency_sum_ms: i64,
    latency_max_ms: i64,
}

fn direct_overview(conn: &Connection, from: i64, to: i64) -> Vec<(i64, ExpectedAgg)> {
    let mut stmt = conn
        .prepare(
            "SELECT started_at / 60000, COUNT(*), \
             SUM(CASE WHEN outcome='success' THEN 1 ELSE 0 END), SUM(CASE WHEN outcome='success' THEN 0 ELSE 1 END), \
             SUM(input_tokens), SUM(output_tokens), SUM(cache_read_tokens), SUM(cache_write_tokens), SUM(reasoning_tokens), \
             SUM(usage_estimated), SUM(retry_count), SUM(COALESCE(total_latency_ms,0)), MAX(COALESCE(total_latency_ms,0)) \
             FROM requests WHERE started_at >= ?1 AND started_at <= ?2 \
             GROUP BY started_at / 60000 ORDER BY 1",
        )
        .expect("prepare overview");
    let rows = stmt
        .query_map(rusqlite::params![from, to], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                ExpectedAgg {
                    request_count: row.get(1)?,
                    success_count: row.get(2)?,
                    error_count: row.get(3)?,
                    input_tokens: row.get(4)?,
                    output_tokens: row.get(5)?,
                    cache_read_tokens: row.get(6)?,
                    cache_write_tokens: row.get(7)?,
                    reasoning_tokens: row.get(8)?,
                    estimated_count: row.get(9)?,
                    retry_total: row.get(10)?,
                    latency_sum_ms: row.get(11)?,
                    latency_max_ms: row.get(12)?,
                },
            ))
        })
        .expect("query overview");
    rows.map(|row| row.expect("overview row")).collect()
}

fn direct_breakdown(
    conn: &Connection,
    column: &str,
    from: i64,
    to: i64,
) -> HashMap<String, ExpectedAgg> {
    let sql = format!(
        "SELECT COALESCE({column}, ''), COUNT(*), \
         SUM(CASE WHEN outcome='success' THEN 1 ELSE 0 END), SUM(CASE WHEN outcome='success' THEN 0 ELSE 1 END), \
         SUM(input_tokens), SUM(output_tokens), SUM(cache_read_tokens), SUM(cache_write_tokens), SUM(reasoning_tokens), \
         SUM(usage_estimated), SUM(retry_count), SUM(COALESCE(total_latency_ms,0)), MAX(COALESCE(total_latency_ms,0)) \
         FROM requests WHERE started_at >= ?1 AND started_at <= ?2 GROUP BY COALESCE({column}, '')"
    );
    let mut stmt = conn.prepare(&sql).expect("prepare breakdown");
    let rows = stmt
        .query_map(rusqlite::params![from, to], |row| {
            Ok((
                row.get::<_, String>(0)?,
                ExpectedAgg {
                    request_count: row.get(1)?,
                    success_count: row.get(2)?,
                    error_count: row.get(3)?,
                    input_tokens: row.get(4)?,
                    output_tokens: row.get(5)?,
                    cache_read_tokens: row.get(6)?,
                    cache_write_tokens: row.get(7)?,
                    reasoning_tokens: row.get(8)?,
                    estimated_count: row.get(9)?,
                    retry_total: row.get(10)?,
                    latency_sum_ms: row.get(11)?,
                    latency_max_ms: row.get(12)?,
                },
            ))
        })
        .expect("query breakdown");
    let mut map = HashMap::new();
    for row in rows {
        let (key, agg) = row.expect("breakdown row");
        map.insert(key, agg);
    }
    map
}

fn row_matches(row: &BreakdownRow, expected: &ExpectedAgg) -> bool {
    row.request_count == expected.request_count
        && row.success_count == expected.success_count
        && row.error_count == expected.error_count
        && row.input_tokens == expected.input_tokens
        && row.output_tokens == expected.output_tokens
        && row.cache_read_tokens == expected.cache_read_tokens
        && row.cache_write_tokens == expected.cache_write_tokens
        && row.reasoning_tokens == expected.reasoning_tokens
        && row.estimated_count == expected.estimated_count
        && row.retry_total == expected.retry_total
        && row.latency_sum_ms == expected.latency_sum_ms
        && row.latency_max_ms == expected.latency_max_ms
}

fn point_matches(point: &OverviewPoint, expected: &ExpectedAgg, minute: i64) -> bool {
    point.bucket_start_ms == minute * 60_000
        && point.request_count == expected.request_count
        && point.success_count == expected.success_count
        && point.error_count == expected.error_count
        && point.input_tokens == expected.input_tokens
        && point.output_tokens == expected.output_tokens
        && point.cache_read_tokens == expected.cache_read_tokens
        && point.cache_write_tokens == expected.cache_write_tokens
        && point.reasoning_tokens == expected.reasoning_tokens
        && point.estimated_count == expected.estimated_count
        && point.retry_total == expected.retry_total
        && point.latency_max_ms == expected.latency_max_ms
        && point.latency_avg_ms
            == (if expected.request_count > 0 {
                Some(expected.latency_sum_ms as f64 / expected.request_count as f64)
            } else {
                None
            })
}

#[tokio::test]
async fn overview_matches_direct_sql_aggregation_over_requests() {
    let seeded = seed_twenty().await;
    let points = seeded
        .admin
        .stats_overview(Some(seeded.base), Some(seeded.to), "1m")
        .await
        .expect("overview");
    assert_eq!(points.len(), 3);
    let conn = Connection::open(seeded.core.store().db_path()).expect("open sqlite");
    let expected = direct_overview(&conn, seeded.base, seeded.to);
    assert_eq!(expected.len(), 3);
    for (point, (minute, agg)) in points.iter().zip(expected.iter()) {
        assert!(
            point_matches(point, agg, *minute),
            "overview mismatch for minute {minute}: point={point:?} expected={agg:?}"
        );
    }
    let total_requests: i64 = points.iter().map(|point| point.request_count).sum();
    assert_eq!(total_requests, 20);
}

#[tokio::test]
async fn breakdown_matches_direct_sql_for_every_dimension() {
    let seeded = seed_twenty().await;
    let conn = Connection::open(seeded.core.store().db_path()).expect("open sqlite");
    for (group_by, column) in [
        ("provider", "provider_id"),
        ("model", "public_model"),
        ("virtual_key", "virtual_key_id"),
        ("outcome", "outcome"),
        ("error_code", "error_code"),
    ] {
        let rows = seeded
            .admin
            .stats_breakdown(Some(seeded.base), Some(seeded.to), group_by)
            .await
            .expect("breakdown");
        let expected = direct_breakdown(&conn, column, seeded.base, seeded.to);
        assert!(!expected.is_empty());
        assert_eq!(rows.len(), expected.len(), "row count for {group_by}");
        for row in &rows {
            let lookup_key = if group_by == "model" {
                row.key
                    .split_once('/')
                    .map(|(_, model)| model.to_string())
                    .unwrap_or_else(|| row.key.clone())
            } else {
                row.key.clone()
            };
            let agg = expected
                .get(&lookup_key)
                .unwrap_or_else(|| panic!("unexpected key {} for {group_by}", row.key));
            assert!(
                row_matches(row, agg),
                "breakdown mismatch {group_by} key={} row={row:?} expected={agg:?}",
                row.key
            );
        }
    }

    let providers = seeded
        .admin
        .stats_breakdown(Some(seeded.base), Some(seeded.to), "provider")
        .await
        .expect("provider breakdown");
    let provider_a = providers
        .iter()
        .find(|row| row.key == seeded.provider_a)
        .expect("provider a row");
    assert_eq!(provider_a.label, "provider-a");
    let provider_b = providers
        .iter()
        .find(|row| row.key == seeded.provider_b)
        .expect("provider b row");
    assert_eq!(provider_b.label, "provider-b");

    let models = seeded
        .admin
        .stats_breakdown(Some(seeded.base), Some(seeded.to), "model")
        .await
        .expect("model breakdown");
    let model_a = models
        .iter()
        .find(|row| row.key == "provider-a/model-a")
        .expect("provider-a/model-a row");
    assert_eq!(model_a.label, "provider-a/model-a");
    let model_b = models
        .iter()
        .find(|row| row.key == "provider-b/model-b")
        .expect("provider-b/model-b row");
    assert_eq!(model_b.label, "provider-b/model-b");

    let vkeys = seeded
        .admin
        .stats_breakdown(Some(seeded.base), Some(seeded.to), "virtual_key")
        .await
        .expect("virtual key breakdown");
    let two = vkeys
        .iter()
        .find(|row| row.key == seeded.vkey2_id)
        .expect("vkey2 row");
    assert_eq!(two.label, "client-two");
    let one = vkeys
        .iter()
        .find(|row| row.key == seeded.vkey1_id)
        .expect("vkey1 row");
    assert_eq!(one.label, "client-one");

    let outcomes = seeded
        .admin
        .stats_breakdown(Some(seeded.base), Some(seeded.to), "outcome")
        .await
        .expect("outcome breakdown");
    assert_eq!(outcomes.len(), 2);
    let success = outcomes
        .iter()
        .find(|row| row.key == "success")
        .expect("success");
    assert_eq!(success.request_count, 10);
    let error = outcomes
        .iter()
        .find(|row| row.key == "error")
        .expect("error");
    assert_eq!(error.request_count, 10);

    let error_codes = seeded
        .admin
        .stats_breakdown(Some(seeded.base), Some(seeded.to), "error_code")
        .await
        .expect("error code breakdown");
    assert!(error_codes
        .iter()
        .any(|row| row.key == "upstream_4xx" && row.request_count == 5));
    assert!(error_codes
        .iter()
        .any(|row| row.key == "upstream_rate_limited" && row.request_count == 5));
}

#[tokio::test]
async fn log_filters_and_detail_retry_chain_are_effective() {
    let seeded = seed_twenty().await;
    let errors = seeded
        .admin
        .list_logs(LogsQuery {
            limit: Some(100),
            outcome: Some("error".to_string()),
            ..Default::default()
        })
        .await
        .expect("error logs");
    assert_eq!(errors.items.len(), 10);
    assert!(errors
        .items
        .iter()
        .all(|row| row.outcome == RequestOutcome::Error));

    let provider_rows = seeded
        .admin
        .list_logs(LogsQuery {
            limit: Some(100),
            provider_id: Some(seeded.provider_a.clone()),
            ..Default::default()
        })
        .await
        .expect("provider filter");
    assert_eq!(provider_rows.items.len(), 10);
    assert!(provider_rows
        .items
        .iter()
        .all(|row| row.provider_id.as_deref() == Some(seeded.provider_a.as_str())));

    let bucket_rows = seeded
        .admin
        .list_logs(LogsQuery {
            limit: Some(100),
            from_ms: Some(seeded.base + 60_000),
            to_ms: Some(seeded.base + 120_000 - 1),
            ..Default::default()
        })
        .await
        .expect("time filter");
    assert_eq!(bucket_rows.items.len(), 7);

    let all_rows = seeded
        .admin
        .list_logs(LogsQuery {
            limit: Some(200),
            ..Default::default()
        })
        .await
        .expect("all logs");
    assert_eq!(all_rows.items.len(), 20);
    for item in &all_rows.items {
        let detail = seeded.admin.get_log(&item.id).await.expect("detail");
        assert_eq!(
            detail.retry_chain.len() as i64,
            detail.retry_count + 1,
            "retry chain length must be retry_count + 1"
        );
    }

    let missing = seeded.admin.get_log("does-not-exist").await;
    assert!(matches!(
        missing,
        Err(relay_core::admin::AdminError::NotFound(_))
    ));
}

#[tokio::test]
async fn log_pagination_walks_all_120_rows_without_duplicates() {
    let dir = tempfile::tempdir().expect("tempdir");
    let core = Arc::new(
        RelayCore::open(CoreConfig::new(
            dir.path(),
            Arc::new(MemorySecretBox::new()),
        ))
        .await
        .expect("open core"),
    );
    let admin = AdminService::new(core.clone());
    let records: Vec<RequestRecord> = (0..120)
        .map(|index| {
            let started_at = 1_700_000_000_000 + index * 1000;
            let mut record = RequestRecord::new(format!("page-req-{index:03}"), started_at);
            record.seq = 0;
            record.finished_at = Some(started_at + 10);
            record.total_latency_ms = Some(10);
            record.http_status = Some(200);
            record.upstream_status = Some(200);
            record.outcome = RequestOutcome::Success;
            record.usage = TokenUsage {
                input_tokens: 2,
                output_tokens: 1,
                estimated: false,
                ..Default::default()
            };
            record.usage_source = UsageSource::Upstream;
            record
        })
        .collect();
    assert_eq!(
        core.store()
            .insert_request_batch(records)
            .await
            .expect("insert 120"),
        120
    );

    let mut ids = HashSet::new();
    let mut before = None;
    let mut pages = 0;
    let mut last_seq = i64::MAX;
    loop {
        let page = admin
            .list_logs(LogsQuery {
                limit: Some(25),
                before_seq: before,
                ..Default::default()
            })
            .await
            .expect("list page");
        assert!(page.items.len() <= 25);
        for item in &page.items {
            assert!(item.seq < last_seq, "pages must be in seq DESC order");
            last_seq = item.seq;
            assert!(ids.insert(item.id.clone()), "duplicate id {}", item.id);
        }
        pages += 1;
        match page.next_before_seq {
            Some(next) => before = Some(next),
            None => break,
        }
        assert!(pages <= 10, "pagination must terminate");
    }
    assert_eq!(pages, 5);
    assert_eq!(ids.len(), 120);

    let after = admin
        .list_logs(LogsQuery {
            limit: Some(10),
            after_seq: Some(1),
            ..Default::default()
        })
        .await
        .expect("after_seq page");
    assert_eq!(after.items.len(), 10);
    assert!(after.items.iter().all(|item| item.seq > 1));
    assert_eq!(after.items[0].seq, 120);
}

#[tokio::test]
async fn validation_and_empty_ranges_are_handled() {
    let seeded = seed_twenty().await;
    let invalid_bucket = seeded.admin.stats_overview(None, None, "2m").await;
    assert!(matches!(
        invalid_bucket,
        Err(relay_core::admin::AdminError::Validation(_))
    ));
    let invalid_group = seeded
        .admin
        .stats_breakdown(None, None, "provider_id")
        .await;
    assert!(matches!(
        invalid_group,
        Err(relay_core::admin::AdminError::Validation(_))
    ));
    let invalid_range = seeded.admin.stats_overview(Some(20), Some(10), "1m").await;
    assert!(matches!(
        invalid_range,
        Err(relay_core::admin::AdminError::Validation(_))
    ));

    let empty_overview = seeded
        .admin
        .stats_overview(Some(1), Some(2), "1m")
        .await
        .expect("empty overview");
    assert!(empty_overview.is_empty());
    for group in ["provider", "model", "virtual_key", "outcome", "error_code"] {
        let empty = seeded
            .admin
            .stats_breakdown(Some(1), Some(2), group)
            .await
            .expect("empty breakdown");
        assert!(empty.is_empty(), "expected empty breakdown for {group}");
    }

    let default_overview = seeded
        .admin
        .stats_overview(None, None, "1h")
        .await
        .expect("default 24h overview");
    let _ = default_overview;
    let _ = &seeded.dir;
}

#[tokio::test]
async fn model_breakdown_distinguishes_providers_with_same_public_model() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut cfg = CoreConfig::new(dir.path(), Arc::new(MemorySecretBox::new()));
    cfg.test_hooks.retry_base_delay_ms = Some(0);
    let core = Arc::new(RelayCore::open(cfg).await.expect("open core"));
    let admin = AdminService::new(core.clone());
    let provider_a = create_provider(
        &core,
        "provider-a",
        "http://127.0.0.1:9/v1",
        "sk-shared-a-1234567890",
    )
    .await;
    let provider_b = create_provider(
        &core,
        "provider-b",
        "http://127.0.0.1:9/v1",
        "sk-shared-b-1234567890",
    )
    .await;
    let model_a = create_model(&core, "shared-model", &provider_a, "up-a").await;
    let model_b = create_model(&core, "shared-model", &provider_b, "up-b").await;
    core.reload_config().await.expect("reload");

    let base = (relay_core::now_ms() / 60_000) * 60_000;
    let record = |id: &str,
                  provider_id: &str,
                  provider_name: &str,
                  model_id: &str,
                  input: u64,
                  output: u64,
                  offset: i64| {
        let mut rec = RequestRecord::new(id, base + offset);
        rec.finished_at = Some(base + offset + 5);
        rec.provider_id = Some(provider_id.to_string());
        rec.provider_name = Some(provider_name.to_string());
        rec.model_id = Some(model_id.to_string());
        rec.public_model = Some("shared-model".to_string());
        rec.outcome = RequestOutcome::Success;
        rec.http_status = Some(200);
        rec.usage = TokenUsage {
            input_tokens: input,
            output_tokens: output,
            ..Default::default()
        };
        rec.usage_source = UsageSource::Upstream;
        rec
    };
    core.store()
        .insert_request_batch(vec![
            record("shared-a-1", &provider_a, "provider-a", &model_a, 10, 2, 10),
            record("shared-a-2", &provider_a, "provider-a", &model_a, 20, 4, 20),
            record("shared-b-1", &provider_b, "provider-b", &model_b, 5, 1, 30),
            record(
                "shared-ghost",
                "missing-provider-id",
                "ghost",
                "ghost-model-id",
                7,
                3,
                40,
            ),
        ])
        .await
        .expect("insert requests");

    let rows = admin
        .stats_breakdown(Some(base), Some(base + 60_000), "model")
        .await
        .expect("model breakdown");
    assert_eq!(rows.len(), 3, "rows={rows:?}");
    let by_key = |key: &str| {
        rows.iter()
            .find(|row| row.key == key)
            .unwrap_or_else(|| panic!("missing model row {key}: {rows:?}"))
    };

    let a = by_key("provider-a/shared-model");
    assert_eq!(a.label, "provider-a/shared-model");
    assert_eq!(a.request_count, 2);
    assert_eq!(a.input_tokens, 30);
    assert_eq!(a.output_tokens, 6);

    let b = by_key("provider-b/shared-model");
    assert_eq!(b.label, "provider-b/shared-model");
    assert_eq!(b.request_count, 1);
    assert_eq!(b.input_tokens, 5);
    assert_eq!(b.output_tokens, 1);

    let ghost = by_key("missing-provider-id/shared-model");
    assert_eq!(ghost.label, "missing-provider-id/shared-model");
    assert_eq!(ghost.request_count, 1);
    assert_eq!(ghost.input_tokens, 7);
    assert_eq!(ghost.output_tokens, 3);
}
