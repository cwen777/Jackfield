use std::collections::HashSet;

use relay_core::domain::{
    KeyStrategy, ModelSource, RequestOutcome, RequestRecord, RetryAttempt, TokenUsage, UsageSource,
};
use relay_core::store::providers::{ModelFilter, NewModel, NewProvider, NewProviderKey};
use relay_core::store::requests::RequestQuery;
use relay_core::store::vkeys::NewVirtualKey;
use relay_core::store::{Store, StoreError};
use serde_json::json;
use tempfile::tempdir;

fn new_provider(name: &str) -> NewProvider {
    NewProvider {
        name: name.to_string(),
        base_url: "http://127.0.0.1:9/v1".to_string(),
        enabled: true,
        key_strategy: KeyStrategy::RoundRobin,
        timeout_ms: 60_000,
        max_retries: 2,
        max_concurrency: None,
        proxy_mode: relay_core::domain::ProxyMode::Direct,
        proxy_url: None,
        proxy_username: None,
        proxy_password_sealed: None,
    }
}

fn new_key(hint: &str) -> NewProviderKey {
    NewProviderKey {
        label: "default".to_string(),
        sealed_key: vec![1, 2, 3, 4],
        key_hint: hint.to_string(),
        weight: 1,
        enabled: true,
    }
}

#[tokio::test]
async fn open_runs_migrations_and_pragmas() {
    let dir = tempdir().expect("tempdir");
    let store = Store::open(dir.path()).expect("open store");
    assert_eq!(store.user_version().await.expect("user_version"), 6);
    assert_eq!(
        store
            .journal_mode()
            .await
            .expect("journal_mode")
            .to_lowercase(),
        "wal"
    );
    assert!(store.foreign_keys_enabled().await.expect("foreign_keys"));
    assert!(dir.path().join("relay.db").exists());
}

#[tokio::test]
async fn crud_roundtrip_and_cascade_delete() {
    let dir = tempdir().expect("tempdir");
    let store = Store::open(dir.path()).expect("open store");

    let (provider, keys) = store
        .create_provider_with_keys(new_provider("provider-one"), vec![new_key("sk-***abcd")])
        .await
        .expect("create provider");
    assert_eq!(keys.len(), 1);
    assert_eq!(provider.name, "provider-one");

    let duplicate = store
        .create_provider(new_provider("provider-one"))
        .await
        .expect_err("duplicate provider name must conflict");
    assert!(matches!(duplicate, StoreError::Conflict(_)));

    let listed_keys = store
        .list_provider_keys(&provider.id)
        .await
        .expect("list keys");
    assert_eq!(listed_keys.len(), 1);
    assert_eq!(listed_keys[0].key_hint, "sk-***abcd");

    let model = store
        .create_model(NewModel {
            public_name: "public-model".to_string(),
            provider_id: provider.id.clone(),
            upstream_name: "upstream-model".to_string(),
            enabled: true,
            context_window: Some(128_000),
            max_output_tokens: Some(4096),
            input_modalities: Some(json!(["text", "image"])),
            output_modalities: Some(json!(["text"])),
            capabilities: Some(json!({"tools": true, "vision": true})),
            pricing: Some(json!({"currency": "USD", "input_per_mtok": 1.5})),
            source: ModelSource::Manual,
            discovered_meta: None,
        })
        .await
        .expect("create model");
    assert_eq!(model.context_window, Some(128_000));
    assert_eq!(model.input_modalities, Some(json!(["text", "image"])));

    let found_model = store
        .get_model(&model.id)
        .await
        .expect("get model")
        .expect("model exists");
    assert_eq!(found_model.public_name, "public-model");
    assert_eq!(found_model.pricing, model.pricing);

    let vk = store
        .create_virtual_key(NewVirtualKey {
            name: "client-one".to_string(),
            key_prefix: "rk-01234567".to_string(),
            key_hash: "hash-one".to_string(),
            key_hint: "rk-0123***cdef".to_string(),
            enabled: true,
            expires_at: None,
            allowed_model_ids: vec![model.id.clone()],
            group_id: None,
            key_plaintext: Some("rk-plaintext-one".to_string()),
        })
        .await
        .expect("create vkey");
    assert!(vk.has_plaintext);
    assert_eq!(
        store
            .get_virtual_key_plaintext(&vk.id)
            .await
            .expect("get plaintext"),
        Some(Some("rk-plaintext-one".to_string()))
    );
    assert_eq!(vk.allowed_model_ids, vec![model.id.clone()]);
    assert_eq!(vk.allowed_models, vec!["public-model".to_string()]);

    let by_hash = store
        .get_virtual_key_by_hash("hash-one")
        .await
        .expect("get vkey by hash")
        .expect("vkey exists");
    assert_eq!(by_hash.id, vk.id);

    let updated_vk = store
        .update_virtual_key(
            &vk.id,
            relay_core::store::vkeys::VirtualKeyPatch {
                name: Some("client-one-renamed".to_string()),
                enabled: Some(false),
                expires_at: Some(Some(12345)),
                group_id: None,
            },
        )
        .await
        .expect("update vkey");
    assert_eq!(updated_vk.name, "client-one-renamed");
    assert!(!updated_vk.enabled);
    assert_eq!(updated_vk.expires_at, Some(12345));

    let cleared = store
        .set_virtual_key_models(&vk.id, &[])
        .await
        .expect("clear whitelist");
    assert!(cleared.allowed_model_ids.is_empty());
    let restored = store
        .set_virtual_key_models(&vk.id, std::slice::from_ref(&model.id))
        .await
        .expect("restore whitelist");
    assert_eq!(restored.allowed_model_ids, vec![model.id.clone()]);

    let discovered = store
        .insert_discovered_models(
            &provider.id,
            &[
                relay_core::store::providers::NewDiscoveredModel {
                    upstream_name: "disc-a".to_string(),
                    context_window: Some(128_000),
                    max_output_tokens: Some(8_192),
                    input_modalities: Some(vec!["text".to_string(), "audio".to_string()]),
                    output_modalities: Some(vec!["text".to_string()]),
                    discovered_meta: Some(json!({"id": "disc-a", "context_length": 128000})),
                },
                relay_core::store::providers::NewDiscoveredModel {
                    upstream_name: "disc-b".to_string(),
                    context_window: Some(1_000_000),
                    max_output_tokens: None,
                    input_modalities: None,
                    output_modalities: None,
                    discovered_meta: None,
                },
                relay_core::store::providers::NewDiscoveredModel {
                    upstream_name: "disc-a".to_string(),
                    context_window: Some(7),
                    max_output_tokens: Some(7),
                    input_modalities: None,
                    output_modalities: None,
                    discovered_meta: None,
                },
            ],
            true,
        )
        .await
        .expect("insert discovered");
    assert_eq!(discovered.len(), 2);
    assert!(discovered
        .iter()
        .all(|entry| entry.source == ModelSource::Discovered));
    assert_eq!(discovered[0].public_name, "disc-a");
    assert_eq!(discovered[0].context_window, Some(128_000));
    assert_eq!(discovered[0].max_output_tokens, Some(8_192));
    assert_eq!(
        discovered[0].input_modalities,
        Some(json!(["text", "audio"]))
    );
    assert_eq!(discovered[0].output_modalities, Some(json!(["text"])));
    assert_eq!(
        discovered[0].discovered_meta,
        Some(json!({"id": "disc-a", "context_length": 128000}))
    );
    assert_eq!(discovered[1].public_name, "disc-b");
    assert_eq!(discovered[1].context_window, Some(1_000_000));
    assert_eq!(discovered[1].max_output_tokens, None);
    assert_eq!(
        discovered[1].input_modalities,
        Some(json!(["text", "image"]))
    );
    assert_eq!(discovered[1].output_modalities, Some(json!(["text"])));

    store
        .delete_provider(&provider.id)
        .await
        .expect("delete provider");

    assert!(store
        .list_provider_keys(&provider.id)
        .await
        .expect("list keys after delete")
        .is_empty());
    assert!(store
        .list_models(ModelFilter {
            provider_id: Some(provider.id.clone()),
            enabled: None,
        })
        .await
        .expect("list models after delete")
        .is_empty());

    let vk_after = store
        .get_virtual_key(&vk.id)
        .await
        .expect("get vkey after provider delete")
        .expect("vkey still exists");
    assert!(vk_after.allowed_model_ids.is_empty());
    assert!(store
        .get_virtual_key_models(&vk.id)
        .await
        .expect("whitelist after delete")
        .is_empty());
}

fn sample_record(index: usize) -> RequestRecord {
    let success = index.is_multiple_of(2);
    let started_at = 1_700_000_000_000 + index as i64 * 1_000;
    let mut record = RequestRecord::new(format!("req-{index}"), started_at);
    record.provider_id = Some("provider-1".to_string());
    record.provider_name = Some("Provider 1".to_string());
    record.public_model = Some("model-a".to_string());
    record.upstream_model = Some("model-a-upstream".to_string());
    record.virtual_key_id = Some("vk-1".to_string());
    record.virtual_key_name = Some("Client".to_string());
    record.finished_at = Some(started_at + 250);
    record.total_latency_ms = Some(100 + index as i64);
    record.upstream_headers_ms = Some(20 + index as i64 % 5);
    record.ttft_ms = if index.is_multiple_of(3) {
        None
    } else {
        Some(10 + index as i64 % 7)
    };
    record.retry_count = (index % 3) as i64;
    record.http_status = Some(if success { 200 } else { 502 });
    record.upstream_status = Some(if success { 200 } else { 500 });
    record.outcome = if success {
        RequestOutcome::Success
    } else {
        RequestOutcome::Error
    };
    record.error_code = if success {
        None
    } else {
        Some("upstream_error".to_string())
    };
    record.retry_chain = if record.retry_count > 0 {
        vec![RetryAttempt {
            attempt: 1,
            provider_id: "provider-1".to_string(),
            key_id: Some("key-1".to_string()),
            key_hint: "sk-***abcd".to_string(),
            status: Some(500),
            error_code: Some("upstream_error".to_string()),
            latency_ms: 55,
        }]
    } else {
        Vec::new()
    };
    record.usage = TokenUsage {
        input_tokens: 10 + index as u64,
        output_tokens: 5 + index as u64,
        cache_read_tokens: 2,
        cache_write_tokens: 1,
        reasoning_tokens: 3,
        estimated: !success,
    };
    record.usage_source = if success {
        UsageSource::Upstream
    } else {
        UsageSource::Estimate
    };
    record
}

#[tokio::test]
async fn concurrent_insert_batches_match_rollup_totals() {
    let dir = tempdir().expect("tempdir");
    let store = Store::open(dir.path()).expect("open store");

    let mut handles = Vec::new();
    for index in 0..100usize {
        let store = store.clone();
        handles.push(tokio::spawn(async move {
            store
                .insert_request_batch(vec![sample_record(index)])
                .await
                .map(|_| ())
        }));
    }
    for handle in handles {
        handle.await.expect("join task").expect("insert batch");
    }

    assert_eq!(store.count_requests().await.expect("count"), 100);
    let rollup = store.rollup_totals().await.expect("rollup totals");
    let requests = store.request_totals().await.expect("request totals");
    assert_eq!(rollup, requests);
    assert_eq!(rollup.request_count, 100);
    assert_eq!(rollup.success_count, 50);
    assert_eq!(rollup.error_count, 50);

    let expected_input: i64 = (0..100usize).map(|i| (10 + i) as i64).sum();
    assert_eq!(rollup.input_tokens, expected_input);
}

#[tokio::test]
async fn cursor_pagination_is_complete_and_ordered() {
    let dir = tempdir().expect("tempdir");
    let store = Store::open(dir.path()).expect("open store");
    let records: Vec<RequestRecord> = (0..250).map(sample_record).collect();
    let inserted = store
        .insert_request_batch(records)
        .await
        .expect("insert batch");
    assert_eq!(inserted, 250);

    let mut collected: Vec<RequestRecord> = Vec::new();
    let mut before_seq = None;
    loop {
        let page = store
            .list_requests(RequestQuery {
                limit: 50,
                before_seq,
                ..Default::default()
            })
            .await
            .expect("list page");
        for pair in page.windows(2) {
            assert!(pair[0].seq > pair[1].seq, "page must be seq DESC");
        }
        let len = page.len();
        before_seq = page.last().map(|record| record.seq);
        collected.extend(page);
        if len < 50 {
            break;
        }
    }

    assert_eq!(collected.len(), 250);
    let unique_ids: HashSet<String> = collected.iter().map(|record| record.id.clone()).collect();
    assert_eq!(unique_ids.len(), 250);
    let unique_seqs: HashSet<i64> = collected.iter().map(|record| record.seq).collect();
    assert_eq!(unique_seqs.len(), 250);
    for pair in collected.windows(2) {
        assert!(pair[0].seq > pair[1].seq, "global order must be seq DESC");
    }
    let first = collected.first().expect("first record");
    assert_eq!(first.seq, 250);
    let last = collected.last().expect("last record");
    assert_eq!(last.seq, 1);
}

#[tokio::test]
async fn virtual_key_plaintext_lookup_distinguishes_missing_and_legacy() {
    let dir = tempdir().expect("tempdir");
    let store = Store::open(dir.path()).expect("open store");

    let plain = store
        .create_virtual_key(NewVirtualKey {
            name: "plain".to_string(),
            key_prefix: "rk-plaintext".to_string(),
            key_hash: "hash-plain".to_string(),
            key_hint: "rk-pl***text".to_string(),
            enabled: true,
            expires_at: None,
            allowed_model_ids: Vec::new(),
            group_id: None,
            key_plaintext: Some("rk-plain-secret".to_string()),
        })
        .await
        .expect("create plain key");
    assert!(plain.has_plaintext);
    assert!(!format!("{plain:?}").contains("rk-plain-secret"));
    assert!(!serde_json::to_string(&plain)
        .expect("serialize plain key")
        .contains("rk-plain-secret"));
    assert_eq!(
        store
            .get_virtual_key_plaintext(&plain.id)
            .await
            .expect("plaintext"),
        Some(Some("rk-plain-secret".to_string()))
    );

    let legacy = store
        .create_virtual_key(NewVirtualKey {
            name: "legacy".to_string(),
            key_prefix: "rk-legacy".to_string(),
            key_hash: "hash-legacy".to_string(),
            key_hint: "rk-leg***gacy".to_string(),
            enabled: true,
            expires_at: None,
            allowed_model_ids: Vec::new(),
            group_id: None,
            key_plaintext: None,
        })
        .await
        .expect("create legacy key");
    assert!(!legacy.has_plaintext);
    assert_eq!(
        store
            .get_virtual_key_plaintext(&legacy.id)
            .await
            .expect("legacy plaintext"),
        Some(None)
    );
    assert_eq!(
        store
            .get_virtual_key_plaintext("missing-id")
            .await
            .expect("missing plaintext"),
        None
    );
}

#[tokio::test]
async fn v4_database_migrates_to_current_and_preserves_virtual_keys() {
    let dir = tempdir().expect("tempdir");
    let existing_id;
    {
        let store = Store::open(dir.path()).expect("open v5 store");
        let existing = store
            .create_virtual_key(NewVirtualKey {
                name: "existing".to_string(),
                key_prefix: "rk-existing".to_string(),
                key_hash: "hash-existing".to_string(),
                key_hint: "rk-exi***ting".to_string(),
                enabled: true,
                expires_at: None,
                allowed_model_ids: Vec::new(),
                group_id: None,
                key_plaintext: Some("rk-existing-secret".to_string()),
            })
            .await
            .expect("create existing key");
        existing_id = existing.id;
    }
    {
        let conn = rusqlite::Connection::open(dir.path().join("relay.db")).expect("open raw");
        conn.execute_batch(
            "ALTER TABLE virtual_keys DROP COLUMN key_plaintext; PRAGMA user_version = 4;",
        )
        .expect("rewind to v4");
        conn.execute(
            "INSERT INTO virtual_keys (id, name, key_prefix, key_hash, key_hint, enabled, created_at, updated_at) VALUES ('legacy-v4', 'legacy-v4', 'rk-legacyv4', 'hash-v4', 'rk-leg***cyv4', 1, 1, 1)",
            [],
        )
        .expect("insert v4 virtual key");
    }

    let store = Store::open(dir.path()).expect("migrate v4 to v5");
    assert_eq!(store.user_version().await.expect("user_version"), 6);

    let legacy = store
        .get_virtual_key("legacy-v4")
        .await
        .expect("get legacy")
        .expect("legacy preserved");
    assert_eq!(legacy.name, "legacy-v4");
    assert!(!legacy.has_plaintext);
    assert_eq!(
        store
            .get_virtual_key_plaintext("legacy-v4")
            .await
            .expect("legacy plaintext"),
        Some(None)
    );

    let existing = store
        .get_virtual_key(&existing_id)
        .await
        .expect("get existing")
        .expect("existing preserved");
    assert_eq!(existing.name, "existing");
    assert!(!existing.has_plaintext);
}

#[tokio::test]
async fn create_model_and_discovered_import_apply_modality_defaults() {
    let dir = tempdir().expect("tempdir");
    let store = Store::open(dir.path()).expect("open store");
    let provider = store
        .create_provider(new_provider("modality-provider"))
        .await
        .expect("create provider");

    let defaulted = store
        .create_model(NewModel {
            public_name: "default-mods".to_string(),
            provider_id: provider.id.clone(),
            upstream_name: "default-mods".to_string(),
            enabled: true,
            context_window: None,
            max_output_tokens: None,
            input_modalities: None,
            output_modalities: None,
            capabilities: None,
            pricing: None,
            source: ModelSource::Manual,
            discovered_meta: None,
        })
        .await
        .expect("create defaulted model");
    assert_eq!(defaulted.input_modalities, Some(json!(["text", "image"])));
    assert_eq!(defaulted.output_modalities, Some(json!(["text"])));

    let explicit_empty = store
        .create_model(NewModel {
            public_name: "empty-mods".to_string(),
            provider_id: provider.id.clone(),
            upstream_name: "empty-mods".to_string(),
            enabled: true,
            context_window: None,
            max_output_tokens: None,
            input_modalities: Some(json!([])),
            output_modalities: Some(json!([])),
            capabilities: None,
            pricing: None,
            source: ModelSource::Manual,
            discovered_meta: None,
        })
        .await
        .expect("create empty-modalities model");
    assert_eq!(explicit_empty.input_modalities, Some(json!([])));
    assert_eq!(explicit_empty.output_modalities, Some(json!([])));
}

#[tokio::test]
async fn touch_virtual_key_is_monotonic_and_ignores_unknown_ids() {
    let dir = tempdir().expect("tempdir");
    let store = Store::open(dir.path()).expect("open store");
    let vkey = store
        .create_virtual_key(NewVirtualKey {
            name: "touch-client".to_string(),
            key_prefix: "rk-touch".to_string(),
            key_hash: "hash-touch".to_string(),
            key_hint: "rk-tou***ch".to_string(),
            enabled: true,
            expires_at: None,
            allowed_model_ids: Vec::new(),
            group_id: None,
            key_plaintext: None,
        })
        .await
        .expect("create vkey");
    assert_eq!(vkey.last_used_at, None);

    store
        .touch_virtual_key(&vkey.id, 1_000)
        .await
        .expect("touch 1000");
    assert_eq!(
        store
            .get_virtual_key(&vkey.id)
            .await
            .expect("get vkey")
            .expect("exists")
            .last_used_at,
        Some(1_000)
    );

    store
        .touch_virtual_key(&vkey.id, 500)
        .await
        .expect("touch earlier");
    assert_eq!(
        store
            .get_virtual_key(&vkey.id)
            .await
            .expect("get vkey")
            .expect("exists")
            .last_used_at,
        Some(1_000),
        "touch must not regress last_used_at"
    );

    store
        .touch_virtual_key(&vkey.id, 2_000)
        .await
        .expect("touch later");
    assert_eq!(
        store
            .get_virtual_key(&vkey.id)
            .await
            .expect("get vkey")
            .expect("exists")
            .last_used_at,
        Some(2_000)
    );

    store.try_touch_virtual_key(&vkey.id, 3_000);
    store
        .touch_virtual_key("barrier", 0)
        .await
        .expect("write barrier");
    assert_eq!(
        store
            .get_virtual_key(&vkey.id)
            .await
            .expect("get vkey")
            .expect("exists")
            .last_used_at,
        Some(3_000),
        "fire-and-forget touch is applied in order"
    );

    store
        .touch_virtual_key("missing-id", 4_000)
        .await
        .expect("unknown id is a quiet no-op");
    assert!(store
        .get_virtual_key("missing-id")
        .await
        .expect("get missing")
        .is_none());
}

#[tokio::test]
async fn v5_database_migrates_to_v6_backfills_modalities_without_overwriting() {
    let dir = tempdir().expect("tempdir");
    let (custom_id, null_id, empty_id);
    {
        let store = Store::open(dir.path()).expect("open store");
        let provider = store
            .create_provider(new_provider("v5-provider"))
            .await
            .expect("create provider");

        let custom = store
            .create_model(NewModel {
                public_name: "custom-modalities".to_string(),
                provider_id: provider.id.clone(),
                upstream_name: "custom-modalities".to_string(),
                enabled: true,
                context_window: Some(640_000),
                max_output_tokens: Some(8_000),
                input_modalities: Some(json!(["text", "audio"])),
                output_modalities: Some(json!(["text", "audio"])),
                capabilities: None,
                pricing: None,
                source: ModelSource::Manual,
                discovered_meta: None,
            })
            .await
            .expect("create custom model");
        let null_model = store
            .create_model(NewModel {
                public_name: "null-modalities".to_string(),
                provider_id: provider.id.clone(),
                upstream_name: "null-modalities".to_string(),
                enabled: true,
                context_window: Some(640_000),
                max_output_tokens: Some(8_000),
                input_modalities: None,
                output_modalities: None,
                capabilities: None,
                pricing: None,
                source: ModelSource::Manual,
                discovered_meta: None,
            })
            .await
            .expect("create null model");
        let empty_model = store
            .create_model(NewModel {
                public_name: "empty-modalities".to_string(),
                provider_id: provider.id.clone(),
                upstream_name: "empty-modalities".to_string(),
                enabled: true,
                context_window: None,
                max_output_tokens: None,
                input_modalities: None,
                output_modalities: None,
                capabilities: None,
                pricing: None,
                source: ModelSource::Manual,
                discovered_meta: None,
            })
            .await
            .expect("create empty model");
        custom_id = custom.id;
        null_id = null_model.id;
        empty_id = empty_model.id;
        store.close().expect("close store");
    }
    {
        let conn = rusqlite::Connection::open(dir.path().join("relay.db")).expect("open raw");
        conn.execute(
            "UPDATE models SET input_modalities = NULL, output_modalities = NULL WHERE id = ?1",
            [&null_id],
        )
        .expect("null modalities");
        conn.execute(
            "UPDATE models SET input_modalities = '[]', output_modalities = '[]' WHERE id = ?1",
            [&empty_id],
        )
        .expect("empty modalities");
        conn.pragma_update(None, "user_version", 5)
            .expect("rewind to v5");
    }

    let store = Store::open(dir.path()).expect("migrate v5 to v6");
    assert_eq!(store.user_version().await.expect("user_version"), 6);

    let custom = store
        .get_model(&custom_id)
        .await
        .expect("get custom")
        .expect("custom preserved");
    assert_eq!(custom.context_window, Some(640_000));
    assert_eq!(custom.input_modalities, Some(json!(["text", "audio"])));
    assert_eq!(custom.output_modalities, Some(json!(["text", "audio"])));

    let null_model = store
        .get_model(&null_id)
        .await
        .expect("get null model")
        .expect("null model preserved");
    assert_eq!(null_model.input_modalities, Some(json!(["text", "image"])));
    assert_eq!(null_model.output_modalities, Some(json!(["text"])));
    assert_eq!(null_model.context_window, Some(640_000));

    let empty_model = store
        .get_model(&empty_id)
        .await
        .expect("get empty model")
        .expect("empty model preserved");
    assert_eq!(empty_model.input_modalities, Some(json!(["text", "image"])));
    assert_eq!(empty_model.output_modalities, Some(json!(["text"])));
}
