use std::collections::HashMap;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{header, HeaderMap, Request, StatusCode};
use axum::Router;
use relay_core::admin::AdminService;
use relay_core::domain::{KeyStrategy, RequestOutcome, RequestRecord, TokenUsage, UsageSource};
use relay_core::secrets::redact;
use relay_core::secrets::{sha256_hex, MemorySecretBox};
use relay_core::store::providers::{NewModel, NewProvider, NewProviderKey};
use relay_core::store::vkeys::NewVirtualKey;
use relay_core::{CoreConfig, RelayCore};
use relay_http::build_router;
use relay_http::state::HttpCfg;
use relay_mock::{Action, MockServer, Script};
use rusqlite::Connection;
use serde_json::{json, Value};
use tempfile::TempDir;
use tower::ServiceExt;

struct App {
    _dir: TempDir,
    core: Arc<RelayCore>,
    router: Router,
    token: String,
    vkey: String,
    provider_id: String,
    vkey_id: String,
}

fn chat_action(status: u16, body: Value) -> Action {
    Action::ChatNonStream {
        status,
        body,
        delay_ms: None,
        headers: HashMap::new(),
    }
}

fn usage_body(prompt: i64, completion: i64, cached: i64, reasoning: i64) -> Value {
    json!({
        "id": "chatcmpl-http-stats",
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

async fn setup(mock_base_url: &str) -> App {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut cfg = CoreConfig::new(dir.path(), Arc::new(MemorySecretBox::new()));
    cfg.test_hooks.retry_base_delay_ms = Some(0);
    let core = Arc::new(RelayCore::open(cfg).await.expect("open core"));
    let admin = AdminService::new(core.clone());
    admin.ensure_admin_token().await.expect("ensure token");
    let token = std::fs::read_to_string(core.admin_token_file())
        .expect("read token file")
        .trim()
        .to_string();

    let key = "sk-http-stats-upstream-1234";
    let sealed = core.seal_provider_key(key).expect("seal");
    let (provider, _) = core
        .store()
        .create_provider_with_keys(
            NewProvider {
                name: "stats-provider".to_string(),
                base_url: mock_base_url.to_string(),
                enabled: true,
                key_strategy: KeyStrategy::RoundRobin,
                timeout_ms: 5000,
                max_retries: 2,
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
    let model = core
        .store()
        .create_model(NewModel {
            public_name: "public-chat".to_string(),
            provider_id: provider.id.clone(),
            upstream_name: "upstream-chat".to_string(),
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
        .expect("create model");
    let vkey = format!("rk-{}", uuid::Uuid::new_v4().simple());
    let vkey_row = core
        .store()
        .create_virtual_key(NewVirtualKey {
            name: "http-client".to_string(),
            key_prefix: vkey[..11].to_string(),
            key_hash: sha256_hex(&vkey),
            key_hint: redact::hint(&vkey),
            enabled: true,
            expires_at: None,
            allowed_model_ids: vec![model.id.clone()],
            group_id: None,
            key_plaintext: None,
        })
        .await
        .expect("create vkey");
    core.reload_config().await.expect("reload");
    let router = build_router(core.clone(), HttpCfg::default());
    App {
        _dir: dir,
        core,
        router,
        token,
        vkey,
        provider_id: provider.id,
        vkey_id: vkey_row.id,
    }
}

async fn send(
    router: &Router,
    method: &str,
    uri: &str,
    headers: &[(&str, &str)],
    body: Option<Value>,
) -> (StatusCode, HeaderMap, Vec<u8>) {
    let mut builder = Request::builder().method(method).uri(uri);
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    let body = match body {
        Some(value) => {
            builder = builder.header(header::CONTENT_TYPE, "application/json");
            Body::from(value.to_string())
        }
        None => Body::empty(),
    };
    let response = router
        .clone()
        .oneshot(builder.body(body).expect("build request"))
        .await
        .expect("oneshot");
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("read body")
        .to_vec();
    (status, headers, bytes)
}

fn header_value<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|value| value.to_str().ok())
}

async fn admin_get(app: &App, uri: &str) -> (StatusCode, Value) {
    let auth = format!("Bearer {}", app.token);
    let (status, _, bytes) = send(
        &app.router,
        "GET",
        uri,
        &[("authorization", auth.as_str())],
        None,
    )
    .await;
    let value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap_or(Value::Null)
    };
    (status, value)
}

fn chat_body() -> Value {
    json!({
        "model": "public-chat",
        "messages": [{"role": "user", "content": "hello"}]
    })
}

async fn post_chat(app: &App) -> (StatusCode, HeaderMap, Vec<u8>) {
    let auth = format!("Bearer {}", app.vkey);
    send(
        &app.router,
        "POST",
        "/v1/chat/completions",
        &[("authorization", auth.as_str())],
        Some(chat_body()),
    )
    .await
}

async fn seed_requests(app: &App) {
    let (status, _, _) = post_chat(app).await;
    assert_eq!(status, StatusCode::OK);

    let (status, _, _) = post_chat(app).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let auth = format!("Bearer {}", app.vkey);
    let (status, headers, _) = send(
        &app.router,
        "POST",
        "/v1/chat/completions",
        &[
            ("authorization", auth.as_str()),
            ("x-request-id", "retry-http-1"),
        ],
        Some(chat_body()),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(header_value(&headers, "x-request-id"), Some("retry-http-1"));

    let (status, _, _) = post_chat(app).await;
    assert_eq!(status, StatusCode::OK);
    app.core.flush_usage().await;
    assert_eq!(app.core.store().count_requests().await.expect("count"), 4);
}

fn mock_script() -> Script {
    Script::new(vec![
        chat_action(200, usage_body(10, 4, 2, 1)),
        chat_action(
            400,
            json!({"error": {"message": "bad param", "type": "invalid_request_error", "code": "x"}}),
        ),
        chat_action(
            500,
            json!({"error": {"message": "boom", "type": "server_error"}}),
        ),
        chat_action(200, usage_body(6, 3, 0, 0)),
        chat_action(200, usage_body(8, 5, 1, 2)),
    ])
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

fn direct_overview(conn: &Connection, from: i64, to: i64) -> HashMap<i64, ExpectedAgg> {
    let mut stmt = conn
        .prepare(
            "SELECT started_at / 60000, COUNT(*), \
             SUM(CASE WHEN outcome='success' THEN 1 ELSE 0 END), SUM(CASE WHEN outcome='success' THEN 0 ELSE 1 END), \
             SUM(input_tokens), SUM(output_tokens), SUM(cache_read_tokens), SUM(cache_write_tokens), SUM(reasoning_tokens), \
             SUM(usage_estimated), SUM(retry_count), SUM(COALESCE(total_latency_ms,0)), MAX(COALESCE(total_latency_ms,0)) \
             FROM requests WHERE started_at >= ?1 AND started_at <= ?2 GROUP BY started_at / 60000",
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
    let mut map = HashMap::new();
    for row in rows {
        let (minute, agg) = row.expect("overview row");
        map.insert(minute, agg);
    }
    map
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

#[tokio::test]
async fn logs_api_filters_pagination_and_detail_match_recorded_rows() {
    let mock = MockServer::start(mock_script());
    let base_url = format!("{}/v1", mock.base_url);
    let app = setup(&base_url).await;
    seed_requests(&app).await;

    let (status, body) = admin_get(&app, "/api/logs").await;
    assert_eq!(status, StatusCode::OK);
    let items = body["items"].as_array().expect("items array");
    assert_eq!(items.len(), 4);
    assert!(body["next_before_seq"].is_null());
    for item in items {
        assert!(item.get("retry_chain").is_none());
        assert!(item["retry_chain_count"].is_number());
        assert!(item["outcome"].is_string());
        assert!(item.get("cache_hit_rate").is_some());
        assert!(item.get("output_tps").is_some());
        let input_tokens = item["input_tokens"].as_u64().expect("input_tokens");
        let output_tokens = item["output_tokens"].as_u64().expect("output_tokens");
        let cache_read_tokens = item["cache_read_tokens"]
            .as_u64()
            .expect("cache_read_tokens");
        if input_tokens == 0 {
            assert!(item["cache_hit_rate"].is_null());
        } else {
            let expected = (cache_read_tokens as f64 / input_tokens as f64).clamp(0.0, 1.0);
            let actual = item["cache_hit_rate"]
                .as_f64()
                .expect("cache_hit_rate number");
            assert!((actual - expected).abs() < 1e-9);
        }
        if output_tokens == 0 {
            assert!(item["output_tps"].is_null());
        } else if let Some(total) = item["total_latency_ms"].as_i64().filter(|total| *total > 0) {
            let expected = output_tokens as f64 / (total as f64 / 1000.0);
            let actual = item["output_tps"].as_f64().expect("output_tps number");
            assert!((actual - expected).abs() < 1e-9);
        } else {
            assert!(item["output_tps"].is_null());
        }
    }
    let error_item = items
        .iter()
        .find(|item| item["outcome"].as_str() == Some("error"))
        .expect("error row");
    assert_eq!(error_item["output_tokens"], 0);
    assert!(error_item["output_tps"].is_null());
    let serialized = body.to_string();
    assert!(!serialized.contains("sk-http-stats-upstream"));
    assert!(!serialized.contains(&app.vkey));

    let (status, page1) = admin_get(&app, "/api/logs?limit=3").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(page1["items"].as_array().expect("items").len(), 3);
    let next = page1["next_before_seq"]
        .as_i64()
        .expect("next_before_seq present on full page");
    let (status, page2) = admin_get(&app, &format!("/api/logs?limit=3&before_seq={next}")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(page2["items"].as_array().expect("items").len(), 1);
    assert!(page2["next_before_seq"].is_null());

    let (status, errors) = admin_get(&app, "/api/logs?outcome=error").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(errors["items"].as_array().expect("items").len(), 1);
    let (status, filtered) = admin_get(&app, "/api/logs?provider_id=stats-provider").await;
    assert_eq!(status, StatusCode::OK);
    let _ = filtered;
    let (status, by_provider) =
        admin_get(&app, &format!("/api/logs?provider_id={}", app.provider_id)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(by_provider["items"].as_array().expect("items").len(), 4);
    let (status, by_vkey) =
        admin_get(&app, &format!("/api/logs?virtual_key_id={}", app.vkey_id)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(by_vkey["items"].as_array().expect("items").len(), 4);
    let (status, by_code) = admin_get(&app, "/api/logs?error_code=upstream_4xx").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(by_code["items"].as_array().expect("items").len(), 1);
    let (status, by_stream) = admin_get(&app, "/api/logs?stream=false").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(by_stream["items"].as_array().expect("items").len(), 4);
    let (status, by_status) = admin_get(&app, "/api/logs?status=400").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(by_status["items"].as_array().expect("items").len(), 1);
    let (status, future) = admin_get(&app, "/api/logs?from=9999999999999").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(future["items"].as_array().expect("items").len(), 0);
    let (status, truncated) = admin_get(&app, "/api/logs?limit=300").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(truncated["items"].as_array().expect("items").len(), 4);

    let (status, body) = admin_get(&app, "/api/logs/retry-http-1").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["retry_count"], 1);
    let chain = body["retry_chain"].as_array().expect("retry_chain array");
    assert_eq!(chain.len(), 2);
    assert_eq!(body["retry_chain_count"], 2);
    assert!(body.get("cache_hit_rate").is_some());
    assert!(body.get("output_tps").is_some());
    assert_eq!(body["cache_hit_rate"].as_f64(), Some(0.0));
    if let Some(total) = body["total_latency_ms"].as_i64().filter(|total| *total > 0) {
        let expected =
            body["output_tokens"].as_u64().expect("output_tokens") as f64 / (total as f64 / 1000.0);
        let actual = body["output_tps"].as_f64().expect("output_tps number");
        assert!((actual - expected).abs() < 1e-9);
    } else {
        assert!(body["output_tps"].is_null());
    }
    assert_eq!(chain[0]["attempt"], 1);
    assert_eq!(chain[0]["status"], 500);
    assert_eq!(chain[1]["attempt"], 2);
    assert_eq!(chain[1]["status"], 200);
    let detail_text = body.to_string();
    assert!(!detail_text.contains("sk-http-stats-upstream"));
    assert!(!detail_text.contains(&app.vkey));

    let (status, missing) = admin_get(&app, "/api/logs/nope-missing").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(missing["error"]["code"], "not_found");

    let (status, invalid_status) = admin_get(&app, "/api/logs?status=abc").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(invalid_status["error"]["code"], "validation_error");
    let (status, invalid_limit) = admin_get(&app, "/api/logs?limit=0").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(invalid_limit["error"]["code"], "validation_error");
    let (status, invalid_outcome) = admin_get(&app, "/api/logs?outcome=bogus").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(invalid_outcome["error"]["code"], "validation_error");

    let (status, _, bytes) = send(&app.router, "GET", "/api/logs", &[], None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let body: Value = serde_json::from_slice(&bytes).expect("error body");
    assert_eq!(body["error"]["code"], "invalid_admin_token");
}

#[tokio::test]
async fn stats_apis_match_direct_sql_over_requests() {
    let mock = MockServer::start(mock_script());
    let base_url = format!("{}/v1", mock.base_url);
    let app = setup(&base_url).await;
    seed_requests(&app).await;

    let to = relay_core::now_ms() + 60_000;
    let conn = Connection::open(app.core.store().db_path()).expect("open sqlite");

    let (status, body) = admin_get(
        &app,
        &format!("/api/stats/overview?from=0&to={to}&bucket=1m"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let points = body.as_array().expect("overview array");
    let expected = direct_overview(&conn, 0, to);
    assert!(!points.is_empty());
    assert_eq!(points.len(), expected.len());
    for point in points {
        let bucket_start = point["bucket_start_ms"].as_i64().expect("bucket_start_ms");
        let minute = bucket_start / 60_000;
        let agg = expected
            .get(&minute)
            .unwrap_or_else(|| panic!("no direct agg for minute {minute}"));
        assert_eq!(point["request_count"].as_i64(), Some(agg.request_count));
        assert_eq!(point["success_count"].as_i64(), Some(agg.success_count));
        assert_eq!(point["error_count"].as_i64(), Some(agg.error_count));
        assert_eq!(point["input_tokens"].as_i64(), Some(agg.input_tokens));
        assert_eq!(point["output_tokens"].as_i64(), Some(agg.output_tokens));
        assert_eq!(
            point["cache_read_tokens"].as_i64(),
            Some(agg.cache_read_tokens)
        );
        assert_eq!(
            point["cache_write_tokens"].as_i64(),
            Some(agg.cache_write_tokens)
        );
        assert_eq!(
            point["reasoning_tokens"].as_i64(),
            Some(agg.reasoning_tokens)
        );
        assert_eq!(point["estimated_count"].as_i64(), Some(agg.estimated_count));
        assert_eq!(point["retry_total"].as_i64(), Some(agg.retry_total));
        assert_eq!(point["latency_max_ms"].as_i64(), Some(agg.latency_max_ms));
        let expected_avg = agg.latency_sum_ms as f64 / agg.request_count as f64;
        let actual_avg = point["latency_avg_ms"].as_f64().expect("latency_avg_ms");
        assert!((actual_avg - expected_avg).abs() < 1e-9);
    }

    for (group_by, column) in [
        ("provider", "provider_id"),
        ("model", "public_model"),
        ("virtual_key", "virtual_key_id"),
        ("outcome", "outcome"),
        ("error_code", "error_code"),
    ] {
        let (status, body) = admin_get(
            &app,
            &format!("/api/stats/breakdown?from=0&to={to}&group_by={group_by}"),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "group_by={group_by}");
        let rows = body.as_array().expect("breakdown array");
        let expected = direct_breakdown(&conn, column, 0, to);
        assert_eq!(rows.len(), expected.len(), "row count {group_by}");
        for row in rows {
            let key = row["key"].as_str().expect("row key");
            let lookup_key = if group_by == "model" {
                key.split_once('/')
                    .map(|(_, model)| model.to_string())
                    .unwrap_or_else(|| key.to_string())
            } else {
                key.to_string()
            };
            let agg = expected
                .get(&lookup_key)
                .unwrap_or_else(|| panic!("unexpected key {key} for {group_by}"));
            assert_eq!(row["request_count"].as_i64(), Some(agg.request_count));
            assert_eq!(row["success_count"].as_i64(), Some(agg.success_count));
            assert_eq!(row["error_count"].as_i64(), Some(agg.error_count));
            assert_eq!(row["input_tokens"].as_i64(), Some(agg.input_tokens));
            assert_eq!(row["output_tokens"].as_i64(), Some(agg.output_tokens));
            assert_eq!(
                row["cache_read_tokens"].as_i64(),
                Some(agg.cache_read_tokens)
            );
            assert_eq!(row["reasoning_tokens"].as_i64(), Some(agg.reasoning_tokens));
            assert_eq!(row["retry_total"].as_i64(), Some(agg.retry_total));
            assert_eq!(row["latency_sum_ms"].as_i64(), Some(agg.latency_sum_ms));
            assert_eq!(row["latency_max_ms"].as_i64(), Some(agg.latency_max_ms));
            assert!(row["label"].is_string());
        }
        if group_by == "provider" {
            let provider_row = rows
                .iter()
                .find(|row| row["key"].as_str() == Some(app.provider_id.as_str()))
                .expect("provider row");
            assert_eq!(provider_row["label"], "stats-provider");
        }
        if group_by == "virtual_key" {
            let vkey_row = rows
                .iter()
                .find(|row| row["key"].as_str() == Some(app.vkey_id.as_str()))
                .expect("vkey row");
            assert_eq!(vkey_row["label"], "http-client");
        }
        if group_by == "model" {
            for row in rows {
                let key = row["key"].as_str().expect("model key");
                assert_eq!(row["label"].as_str(), Some(key));
                assert!(
                    key.starts_with("stats-provider/"),
                    "model key must be provider-qualified: {key}"
                );
            }
        }
    }

    let (status, body) = admin_get(&app, "/api/stats/overview?bucket=1m").await;
    assert_eq!(status, StatusCode::OK);
    assert!(!body.as_array().expect("overview array").is_empty());
    let (status, body) = admin_get(&app, "/api/stats/breakdown?group_by=outcome").await;
    assert_eq!(status, StatusCode::OK);
    assert!(!body.as_array().expect("breakdown array").is_empty());

    let (status, empty) = admin_get(&app, "/api/stats/overview?from=1&to=2&bucket=1m").await;
    assert_eq!(status, StatusCode::OK);
    assert!(empty.as_array().expect("array").is_empty());
    let (status, empty) =
        admin_get(&app, "/api/stats/breakdown?from=1&to=2&group_by=provider").await;
    assert_eq!(status, StatusCode::OK);
    assert!(empty.as_array().expect("array").is_empty());

    let (status, bad_bucket) = admin_get(&app, "/api/stats/overview?bucket=2m").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(bad_bucket["error"]["code"], "validation_error");
    let (status, bad_group) = admin_get(&app, "/api/stats/breakdown?group_by=bogus").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(bad_group["error"]["code"], "validation_error");
    let (status, missing_group) = admin_get(&app, "/api/stats/breakdown").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(missing_group["error"]["code"], "validation_error");
    let (status, bad_from) = admin_get(&app, "/api/stats/overview?from=abc").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(bad_from["error"]["code"], "validation_error");
    let (status, bad_range) = admin_get(&app, "/api/stats/overview?from=20&to=10&bucket=1m").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(bad_range["error"]["code"], "validation_error");
}

#[tokio::test]
async fn breakdown_model_distinguishes_providers_over_http() {
    let app = setup("http://127.0.0.1:9/v1").await;
    let second = app
        .core
        .store()
        .create_provider(NewProvider {
            name: "second-provider".to_string(),
            base_url: "http://127.0.0.1:9/v1".to_string(),
            enabled: true,
            key_strategy: KeyStrategy::RoundRobin,
            timeout_ms: 5000,
            max_retries: 0,
            max_concurrency: None,
            proxy_mode: relay_core::domain::ProxyMode::Direct,
            proxy_url: None,
            proxy_username: None,
            proxy_password_sealed: None,
        })
        .await
        .expect("create second provider");
    app.core.reload_config().await.expect("reload");

    let base = (relay_core::now_ms() / 60_000) * 60_000;
    let record = |id: &str, provider_id: &str, input: u64, offset: i64| {
        let mut rec = RequestRecord::new(id, base + offset);
        rec.finished_at = Some(base + offset + 5);
        rec.provider_id = Some(provider_id.to_string());
        rec.public_model = Some("public-chat".to_string());
        rec.virtual_key_id = Some(app.vkey_id.clone());
        rec.outcome = RequestOutcome::Success;
        rec.http_status = Some(200);
        rec.usage = TokenUsage {
            input_tokens: input,
            output_tokens: 1,
            ..Default::default()
        };
        rec.usage_source = UsageSource::Upstream;
        rec
    };
    app.core
        .store()
        .insert_request_batch(vec![
            record("http-shared-a-1", &app.provider_id, 10, 10),
            record("http-shared-a-2", &app.provider_id, 20, 20),
            record("http-shared-b-1", &second.id, 5, 30),
        ])
        .await
        .expect("insert requests");

    let to = base + 60_000;
    let (status, body) = admin_get(
        &app,
        &format!("/api/stats/breakdown?from={base}&to={to}&group_by=model"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "breakdown: {body}");
    let rows = body.as_array().expect("breakdown array");
    assert_eq!(rows.len(), 2, "rows={rows:?}");
    let by_key = |key: &str| {
        rows.iter()
            .find(|row| row["key"].as_str() == Some(key))
            .unwrap_or_else(|| panic!("missing model row {key}: {rows:?}"))
    };

    let first = by_key("stats-provider/public-chat");
    assert_eq!(first["label"], "stats-provider/public-chat");
    assert_eq!(first["request_count"], 2);
    assert_eq!(first["input_tokens"], 30);
    assert_eq!(first["output_tokens"], 2);

    let other = by_key("second-provider/public-chat");
    assert_eq!(other["label"], "second-provider/public-chat");
    assert_eq!(other["request_count"], 1);
    assert_eq!(other["input_tokens"], 5);
    assert_eq!(other["output_tokens"], 1);
}
