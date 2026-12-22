use std::collections::HashMap;
use std::sync::Arc;

use relay_core::admin::providers::{
    CreateModelInput, CreateProviderInput, DiscoverInput, DiscoveredModelDetail,
    EnrichModelsResult, UpdateModelInput,
};
use relay_core::admin::AdminService;
use relay_core::domain::{ApiKeyInput, ModelSource};
use relay_core::metadata::ModelsDevConfig;
use relay_core::secrets::MemorySecretBox;
use relay_core::{now_ms, CoreConfig, RelayCore};
use relay_mock::{Action, MockServer, Script};
use serde_json::{json, Value};
use tempfile::TempDir;

async fn open_admin(
    dir: &TempDir,
    models_dev: ModelsDevConfig,
) -> (Arc<MemorySecretBox>, Arc<RelayCore>, AdminService) {
    let secret_box = Arc::new(MemorySecretBox::new());
    let mut cfg = CoreConfig::new(dir.path(), secret_box.clone());
    cfg.test_hooks.models_dev = Some(models_dev);
    let core = Arc::new(RelayCore::open(cfg).await.expect("open core"));
    let admin = AdminService::new(core.clone());
    (secret_box, core, admin)
}

fn provider_input(name: &str, base_url: &str) -> CreateProviderInput {
    CreateProviderInput {
        name: name.to_string(),
        base_url: base_url.to_string(),
        enabled: None,
        key_strategy: None,
        timeout_ms: Some(5_000),
        max_retries: None,
        max_concurrency: None,
        proxy_mode: None,
        proxy_url: None,
        proxy_username: None,
        proxy_password: None,
        api_keys: vec![ApiKeyInput {
            label: "primary".to_string(),
            api_key: "sk-metadata1234567890".to_string(),
            weight: 1,
        }],
    }
}

fn model_input(
    provider_id: &str,
    public_name: &str,
    upstream_name: &str,
    context_window: Option<i64>,
    max_output_tokens: Option<i64>,
) -> CreateModelInput {
    CreateModelInput {
        public_name: public_name.to_string(),
        provider_id: provider_id.to_string(),
        upstream_name: upstream_name.to_string(),
        enabled: None,
        context_window,
        max_output_tokens,
        input_modalities: None,
        output_modalities: None,
        capabilities: None,
        pricing: None,
        source: None,
        discovered_meta: None,
    }
}

fn models_action(ids: &[&str], items: Vec<Value>) -> Action {
    Action::Models {
        status: 200,
        ids: ids.iter().map(|id| (*id).to_string()).collect(),
        items,
    }
}

fn write_cache(dir: &TempDir, fetched_at_ms: i64, index: Value) {
    let cache = json!({"fetched_at_ms": fetched_at_ms, "index": index});
    std::fs::write(dir.path().join("models-dev-cache.json"), cache.to_string())
        .expect("write models.dev cache");
}

fn find_detail<'a>(details: &'a [DiscoveredModelDetail], id: &str) -> &'a DiscoveredModelDetail {
    details.iter().find(|detail| detail.id == id).expect(id)
}

#[tokio::test]
async fn discover_details_prefer_upstream_metadata_aliases() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (_, _, admin) = open_admin(&dir, ModelsDevConfig::disabled(dir.path())).await;
    let server = MockServer::start(Script::new(vec![models_action(
        &["top", "nested", "limit", "invalid"],
        vec![
            json!({
                "id": "top",
                "context_length": 128000,
                "context_window": 1,
                "max_output_tokens": 8192,
                "architecture": {
                    "input_modalities": ["Text", "image", "text", " "],
                    "output_modalities": ["TEXT"]
                }
            }),
            json!({
                "id": "nested",
                "top_provider": {"context_length": 200000, "max_output_tokens": 16384},
                "limit": {"context": 1, "output": 2},
                "input_modalities": ["TEXT", "audio"],
                "output_modalities": ["text"]
            }),
            json!({
                "id": "limit",
                "limit": {"context": 300000, "output": 32000},
                "modalities": {"input": ["text"], "output": ["text", "image"]}
            }),
            json!({
                "id": "invalid",
                "context_length": 0,
                "max_output_tokens": 200000000
            }),
        ],
    )]));
    let provider = admin
        .create_provider(provider_input("meta", &format!("{}/v1", server.base_url)))
        .await
        .expect("create provider");
    let result = admin
        .discover_models(
            &provider.provider.id,
            DiscoverInput {
                import: false,
                default_enabled: true,
            },
        )
        .await
        .expect("discover");
    assert_eq!(
        result.upstream_models,
        vec!["top", "nested", "limit", "invalid"]
    );

    let top = find_detail(&result.details, "top");
    assert_eq!(top.context_window, Some(128000));
    assert_eq!(top.max_output_tokens, Some(8192));
    assert_eq!(top.context_source, "upstream");
    assert_eq!(top.max_output_source.as_deref(), Some("upstream"));
    assert_eq!(
        top.input_modalities,
        Some(vec!["text".to_string(), "image".to_string()])
    );
    assert_eq!(top.output_modalities, Some(vec!["text".to_string()]));
    assert_eq!(
        top.discovered_meta.as_ref().expect("raw meta")["context_window"],
        1
    );

    let nested = find_detail(&result.details, "nested");
    assert_eq!(nested.context_window, Some(200000));
    assert_eq!(nested.max_output_tokens, Some(16384));
    assert_eq!(nested.context_source, "upstream");
    assert_eq!(
        nested.input_modalities,
        Some(vec!["text".to_string(), "audio".to_string()])
    );
    assert_eq!(nested.output_modalities, Some(vec!["text".to_string()]));

    let limit = find_detail(&result.details, "limit");
    assert_eq!(limit.context_window, Some(300000));
    assert_eq!(limit.max_output_tokens, Some(32000));
    assert_eq!(limit.input_modalities, Some(vec!["text".to_string()]));
    assert_eq!(
        limit.output_modalities,
        Some(vec!["text".to_string(), "image".to_string()])
    );

    let invalid = find_detail(&result.details, "invalid");
    assert_eq!(invalid.context_window, Some(256_000));
    assert_eq!(invalid.context_source, "default");
    assert_eq!(invalid.max_output_tokens, None);
    assert_eq!(invalid.max_output_source, None);
    assert_eq!(invalid.input_modalities, None);
    assert_eq!(invalid.output_modalities, None);
    assert_eq!(
        invalid.discovered_meta.as_ref().expect("raw meta")["context_length"],
        0
    );
}

#[tokio::test]
async fn discover_details_fill_from_models_dev_cache_then_default() {
    let dir = tempfile::tempdir().expect("tempdir");
    write_cache(
        &dir,
        now_ms(),
        json!({
            "deepseek": {
                "deepseek-chat": {"context": 64000, "output": 8192, "canonical": null},
                "deepseek-reasoner": {"context": 128000, "output": null, "canonical": null}
            }
        }),
    );
    let (_, _, admin) = open_admin(&dir, ModelsDevConfig::from_urls(dir.path(), Vec::new())).await;
    let server = MockServer::start(Script::new(vec![models_action(
        &[
            "DeepSeek-Chat",
            "deepseek/deepseek-reasoner",
            "upstream-partial",
            "deepseek-chat",
            "unknown-model",
        ],
        vec![
            json!({"id": "upstream-partial", "context_length": 32768}),
            json!({"id": "deepseek-chat", "context_length": 32768}),
        ],
    )]));
    let provider = admin
        .create_provider(provider_input(
            "DeepSeek",
            &format!("{}/v1", server.base_url),
        ))
        .await
        .expect("create provider");
    let result = admin
        .discover_models(
            &provider.provider.id,
            DiscoverInput {
                import: false,
                default_enabled: true,
            },
        )
        .await
        .expect("discover");

    let exact = find_detail(&result.details, "DeepSeek-Chat");
    assert_eq!(exact.context_window, Some(64000));
    assert_eq!(exact.max_output_tokens, Some(8192));
    assert_eq!(exact.context_source, "models_dev");
    assert_eq!(exact.max_output_source.as_deref(), Some("models_dev"));

    let prefixed = find_detail(&result.details, "deepseek/deepseek-reasoner");
    assert_eq!(prefixed.context_window, Some(128000));
    assert_eq!(prefixed.max_output_tokens, None);
    assert_eq!(prefixed.context_source, "models_dev");
    assert_eq!(prefixed.max_output_source, None);

    let partial = find_detail(&result.details, "upstream-partial");
    assert_eq!(partial.context_window, Some(32768));
    assert_eq!(partial.context_source, "upstream");
    assert_eq!(partial.max_output_tokens, None);
    assert_eq!(partial.max_output_source, None);

    let mixed = find_detail(&result.details, "deepseek-chat");
    assert_eq!(mixed.context_window, Some(32768));
    assert_eq!(mixed.context_source, "upstream");
    assert_eq!(mixed.max_output_tokens, Some(8192));
    assert_eq!(mixed.max_output_source.as_deref(), Some("models_dev"));

    let unknown = find_detail(&result.details, "unknown-model");
    assert_eq!(unknown.context_window, Some(256_000));
    assert_eq!(unknown.context_source, "default");
    assert_eq!(unknown.max_output_tokens, None);
    assert_eq!(unknown.max_output_source, None);
}

#[tokio::test]
async fn discover_import_persists_resolved_metadata() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (_, _core, admin) = open_admin(&dir, ModelsDevConfig::disabled(dir.path())).await;
    let action = || {
        models_action(
            &["meta-import", "default-import"],
            vec![json!({
                "id": "meta-import",
                "context_length": 128000,
                "max_output_tokens": 8192,
                "architecture": {
                    "input_modalities": ["text", "image"],
                    "output_modalities": ["text", "audio"]
                }
            })],
        )
    };
    let server = MockServer::start(Script::new(vec![action(), action()]));
    let provider = admin
        .create_provider(provider_input(
            "import-prov",
            &format!("{}/v1", server.base_url),
        ))
        .await
        .expect("create provider");
    let first = admin
        .discover_models(
            &provider.provider.id,
            DiscoverInput {
                import: true,
                default_enabled: true,
            },
        )
        .await
        .expect("discover import");
    assert_eq!(first.imported.len(), 2);
    let imported_meta = first
        .imported
        .iter()
        .find(|model| model.public_name == "meta-import")
        .expect("meta-import imported");
    assert_eq!(imported_meta.upstream_name, "meta-import");
    assert_eq!(imported_meta.context_window, Some(128000));
    assert_eq!(imported_meta.max_output_tokens, Some(8192));
    assert_eq!(imported_meta.source, ModelSource::Discovered);
    assert_eq!(
        imported_meta.input_modalities,
        Some(json!(["text", "image"]))
    );
    assert_eq!(
        imported_meta.output_modalities,
        Some(json!(["text", "audio"]))
    );
    assert_eq!(
        imported_meta.discovered_meta.as_ref().expect("raw meta")["context_length"],
        128000
    );
    let imported_default = first
        .imported
        .iter()
        .find(|model| model.public_name == "default-import")
        .expect("default-import imported");
    assert_eq!(imported_default.context_window, Some(256_000));
    assert_eq!(imported_default.max_output_tokens, None);
    assert_eq!(
        imported_default.input_modalities,
        Some(json!(["text", "image"]))
    );
    assert_eq!(imported_default.output_modalities, Some(json!(["text"])));
    assert_eq!(
        imported_default.discovered_meta.as_ref().expect("raw meta")["id"],
        "default-import"
    );
    let meta_detail = find_detail(&first.details, "meta-import");
    assert_eq!(
        meta_detail.input_modalities,
        Some(vec!["text".to_string(), "image".to_string()])
    );
    assert_eq!(
        meta_detail.output_modalities,
        Some(vec!["text".to_string(), "audio".to_string()])
    );
    let default_detail = find_detail(&first.details, "default-import");
    assert_eq!(default_detail.input_modalities, None);
    assert_eq!(default_detail.output_modalities, None);

    let stored = admin.list_models(None, None).await.expect("list models");
    assert_eq!(stored.len(), 2);
    let stored_meta = stored
        .iter()
        .find(|model| model.public_name == "meta-import")
        .expect("stored meta");
    assert_eq!(stored_meta.context_window, Some(128000));
    assert_eq!(stored_meta.max_output_tokens, Some(8192));
    assert_eq!(stored_meta.input_modalities, Some(json!(["text", "image"])));
    assert_eq!(
        stored_meta.output_modalities,
        Some(json!(["text", "audio"]))
    );
    assert_eq!(
        stored_meta.discovered_meta.as_ref().expect("stored raw")["max_output_tokens"],
        8192
    );

    let second = admin
        .discover_models(
            &provider.provider.id,
            DiscoverInput {
                import: true,
                default_enabled: true,
            },
        )
        .await
        .expect("second discover import");
    assert!(second.imported.is_empty());
    assert_eq!(admin.list_models(None, None).await.expect("list").len(), 2);
}

#[tokio::test]
async fn models_dev_fetches_from_stub_url_and_writes_cache_once() {
    let dir = tempfile::tempdir().expect("tempdir");
    let api_payload = json!({
        "stub": {
            "models": {
                "stub-model": {
                    "id": "stub-model",
                    "limit": {"context": 77777, "output": 1234},
                    "canonical_model_id": null
                }
            }
        }
    });
    let server = MockServer::start(Script::new(vec![
        models_action(&["stub-model"], Vec::new()),
        Action::ChatNonStream {
            status: 200,
            body: api_payload,
            delay_ms: None,
            headers: HashMap::new(),
        },
        models_action(&["stub-model"], Vec::new()),
    ]));
    let url = format!("{}/api.json", server.base_url);
    let (_, _, admin) = open_admin(&dir, ModelsDevConfig::from_urls(dir.path(), vec![url])).await;
    let provider = admin
        .create_provider(provider_input("stub", &format!("{}/v1", server.base_url)))
        .await
        .expect("create provider");
    let first = admin
        .discover_models(
            &provider.provider.id,
            DiscoverInput {
                import: false,
                default_enabled: true,
            },
        )
        .await
        .expect("discover");
    let detail = find_detail(&first.details, "stub-model");
    assert_eq!(detail.context_window, Some(77777));
    assert_eq!(detail.max_output_tokens, Some(1234));
    assert_eq!(detail.context_source, "models_dev");
    assert_eq!(detail.max_output_source.as_deref(), Some("models_dev"));
    assert_eq!(server.request_count(), 2);

    let cache_text =
        std::fs::read_to_string(dir.path().join("models-dev-cache.json")).expect("cache written");
    let cache: Value = serde_json::from_str(&cache_text).expect("cache json");
    assert!(cache["fetched_at_ms"].as_i64().expect("fetched_at_ms") > 0);
    assert_eq!(cache["index"]["stub"]["stub-model"]["context"], 77777);
    assert_eq!(cache["index"]["stub"]["stub-model"]["output"], 1234);
    assert!(cache["index"]["stub"]["stub-model"]["canonical"].is_null());

    let second = admin
        .discover_models(
            &provider.provider.id,
            DiscoverInput {
                import: false,
                default_enabled: true,
            },
        )
        .await
        .expect("second discover");
    assert_eq!(
        find_detail(&second.details, "stub-model").context_window,
        Some(77777)
    );
    assert_eq!(server.request_count(), 3);
}

#[tokio::test]
async fn models_dev_uses_stale_disk_cache_when_fetch_fails() {
    let dir = tempfile::tempdir().expect("tempdir");
    write_cache(
        &dir,
        now_ms() - 25 * 60 * 60 * 1000,
        json!({
            "stale": {
                "stale-model": {"context": 55000, "output": 100, "canonical": null}
            }
        }),
    );
    let server = MockServer::start(Script::new(vec![
        models_action(&["stale-model"], Vec::new()),
        failing_body(),
    ]));
    let url = format!("{}/api.json", server.base_url);
    let (_, _, admin) = open_admin(&dir, ModelsDevConfig::from_urls(dir.path(), vec![url])).await;
    let provider = admin
        .create_provider(provider_input("stale", &format!("{}/v1", server.base_url)))
        .await
        .expect("create provider");
    let result = admin
        .discover_models(
            &provider.provider.id,
            DiscoverInput {
                import: false,
                default_enabled: true,
            },
        )
        .await
        .expect("discover");
    let detail = find_detail(&result.details, "stale-model");
    assert_eq!(detail.context_window, Some(55000));
    assert_eq!(detail.max_output_tokens, Some(100));
    assert_eq!(detail.context_source, "models_dev");
    assert_eq!(detail.max_output_source.as_deref(), Some("models_dev"));
    assert_eq!(server.request_count(), 2);
}

fn failing_body() -> Action {
    Action::ChatNonStream {
        status: 500,
        body: json!({"error": {"message": "boom"}}),
        delay_ms: None,
        headers: HashMap::new(),
    }
}

#[tokio::test]
async fn discover_offline_metadata_failure_falls_back_to_default() {
    let dir = tempfile::tempdir().expect("tempdir");
    let server = MockServer::start(Script::new(vec![
        models_action(&["offline-model"], Vec::new()),
        failing_body(),
    ]));
    let url = format!("{}/api.json", server.base_url);
    let (_, _, admin) = open_admin(&dir, ModelsDevConfig::from_urls(dir.path(), vec![url])).await;
    let provider = admin
        .create_provider(provider_input(
            "offline",
            &format!("{}/v1", server.base_url),
        ))
        .await
        .expect("create provider");
    let result = admin
        .discover_models(
            &provider.provider.id,
            DiscoverInput {
                import: false,
                default_enabled: true,
            },
        )
        .await
        .expect("discover");
    let detail = find_detail(&result.details, "offline-model");
    assert_eq!(detail.context_window, Some(256_000));
    assert_eq!(detail.context_source, "default");
    assert_eq!(detail.max_output_tokens, None);
    assert_eq!(detail.max_output_source, None);
    assert_eq!(server.request_count(), 2);
}

#[tokio::test]
async fn enrich_fills_missing_fields_by_priority_without_overwriting() {
    let dir = tempfile::tempdir().expect("tempdir");
    write_cache(
        &dir,
        now_ms(),
        json!({
            "deepseek": {
                "dev-model": {"context": 111000, "output": 2222, "canonical": null}
            }
        }),
    );
    let (_, _, admin) = open_admin(&dir, ModelsDevConfig::from_urls(dir.path(), Vec::new())).await;
    let server = MockServer::start(Script::new(vec![models_action(
        &[
            "up-a",
            "pub-fallback",
            "dev-model",
            "existing-complete",
            "existing-context-only",
        ],
        vec![
            json!({"id": "up-a", "context_length": 128000, "max_output_tokens": 8192}),
            json!({"id": "pub-fallback", "context_length": 64000, "max_output_tokens": 4096}),
            json!({"id": "dev-model"}),
            json!({"id": "existing-complete", "context_length": 99999, "max_output_tokens": 999}),
            json!({"id": "existing-context-only", "context_length": 123, "max_output_tokens": 321}),
        ],
    )]));
    let provider = admin
        .create_provider(provider_input(
            "deepseek",
            &format!("{}/v1", server.base_url),
        ))
        .await
        .expect("create provider");
    let provider_id = provider.provider.id.clone();
    let models = [
        ("up-a", "up-a", None, None),
        ("pub-fallback", "missing-upstream", None, None),
        ("dev-public", "dev-model", None, None),
        ("dev-model", "nope", None, None),
        ("unknown-model", "unknown-model", None, None),
        ("existing-complete", "existing-complete", Some(42), Some(7)),
        (
            "existing-context-only",
            "existing-context-only",
            Some(55555),
            None,
        ),
    ];
    for (public_name, upstream_name, context_window, max_output_tokens) in models {
        admin
            .create_model(model_input(
                &provider_id,
                public_name,
                upstream_name,
                context_window,
                max_output_tokens,
            ))
            .await
            .expect("create model");
    }

    let first = admin.enrich_models().await.expect("enrich");
    assert_eq!(
        first,
        EnrichModelsResult {
            scanned: 7,
            updated: 6
        }
    );
    assert_eq!(server.request_count(), 1);

    let list = admin.list_models(None, None).await.expect("list models");
    let by_name = |name: &str| {
        list.iter()
            .find(|model| model.public_name == name)
            .unwrap_or_else(|| panic!("missing model {name}"))
    };
    assert_eq!(by_name("up-a").context_window, Some(128000));
    assert_eq!(by_name("up-a").max_output_tokens, Some(8192));
    assert_eq!(by_name("pub-fallback").context_window, Some(64000));
    assert_eq!(by_name("pub-fallback").max_output_tokens, Some(4096));
    assert_eq!(by_name("dev-public").context_window, Some(111000));
    assert_eq!(by_name("dev-public").max_output_tokens, Some(2222));
    assert_eq!(by_name("dev-model").context_window, Some(111000));
    assert_eq!(by_name("dev-model").max_output_tokens, Some(2222));
    assert_eq!(by_name("unknown-model").context_window, Some(256_000));
    assert_eq!(by_name("unknown-model").max_output_tokens, None);
    assert_eq!(by_name("existing-complete").context_window, Some(42));
    assert_eq!(by_name("existing-complete").max_output_tokens, Some(7));
    assert_eq!(by_name("existing-context-only").context_window, Some(55555));
    assert_eq!(
        by_name("existing-context-only").max_output_tokens,
        Some(321)
    );

    let second = admin.enrich_models().await.expect("second enrich");
    assert_eq!(
        second,
        EnrichModelsResult {
            scanned: 7,
            updated: 0
        }
    );
    assert_eq!(server.request_count(), 2);
}

#[tokio::test]
async fn enrich_skips_disabled_providers_and_network_when_nothing_missing() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (_, _, admin) = open_admin(&dir, ModelsDevConfig::disabled(dir.path())).await;
    let server = MockServer::start(Script::new(Vec::<Action>::new()));
    let mut input = provider_input("disabled-prov", &format!("{}/v1", server.base_url));
    input.enabled = Some(false);
    let provider = admin.create_provider(input).await.expect("create provider");
    admin
        .create_model(model_input(
            &provider.provider.id,
            "missing-model",
            "missing-model",
            None,
            None,
        ))
        .await
        .expect("create missing model");

    let first = admin.enrich_models().await.expect("enrich");
    assert_eq!(
        first,
        EnrichModelsResult {
            scanned: 1,
            updated: 1
        }
    );
    assert_eq!(server.request_count(), 0);
    let list = admin.list_models(None, None).await.expect("list");
    assert_eq!(list[0].context_window, Some(256_000));
    assert_eq!(list[0].max_output_tokens, None);

    admin
        .create_model(model_input(
            &provider.provider.id,
            "complete-model",
            "complete-model",
            Some(100),
            Some(50),
        ))
        .await
        .expect("create complete model");
    let second = admin.enrich_models().await.expect("second enrich");
    assert_eq!(
        second,
        EnrichModelsResult {
            scanned: 2,
            updated: 0
        }
    );
    assert_eq!(server.request_count(), 0);
}

#[tokio::test]
async fn enrich_offline_upstream_and_metadata_failures_fall_back_to_default() {
    let dir = tempfile::tempdir().expect("tempdir");
    let server = MockServer::start(Script::new(vec![
        Action::Models {
            status: 500,
            ids: Vec::new(),
            items: Vec::new(),
        },
        failing_body(),
    ]));
    let url = format!("{}/api.json", server.base_url);
    let (_, _, admin) = open_admin(&dir, ModelsDevConfig::from_urls(dir.path(), vec![url])).await;
    let provider = admin
        .create_provider(provider_input("dead", &format!("{}/v1", server.base_url)))
        .await
        .expect("create provider");
    admin
        .create_model(model_input(
            &provider.provider.id,
            "dead-model",
            "dead-model",
            None,
            None,
        ))
        .await
        .expect("create model");
    let result = admin.enrich_models().await.expect("enrich should not fail");
    assert_eq!(
        result,
        EnrichModelsResult {
            scanned: 1,
            updated: 1
        }
    );
    let list = admin.list_models(None, None).await.expect("list");
    assert_eq!(list[0].context_window, Some(256_000));
    assert_eq!(list[0].max_output_tokens, None);
    assert_eq!(server.request_count(), 2);
}

#[tokio::test]
async fn create_model_applies_modality_defaults_and_preserves_explicit_values() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (_, _, admin) = open_admin(&dir, ModelsDevConfig::disabled(dir.path())).await;
    let provider = admin
        .create_provider(provider_input("mods-prov", "http://127.0.0.1:9/v1"))
        .await
        .expect("create provider");
    let provider_id = provider.provider.id.clone();

    let defaulted = admin
        .create_model(model_input(
            &provider_id,
            "default-mods",
            "default-mods",
            None,
            None,
        ))
        .await
        .expect("create defaulted model");
    assert_eq!(defaulted.input_modalities, Some(json!(["text", "image"])));
    assert_eq!(defaulted.output_modalities, Some(json!(["text"])));

    let explicit = admin
        .create_model(CreateModelInput {
            input_modalities: Some(json!(["text"])),
            output_modalities: Some(json!(["text", "audio"])),
            ..model_input(&provider_id, "explicit-mods", "explicit-mods", None, None)
        })
        .await
        .expect("create explicit model");
    assert_eq!(explicit.input_modalities, Some(json!(["text"])));
    assert_eq!(explicit.output_modalities, Some(json!(["text", "audio"])));

    let explicit_empty = admin
        .create_model(CreateModelInput {
            input_modalities: Some(json!([])),
            output_modalities: Some(json!([])),
            ..model_input(&provider_id, "empty-mods", "empty-mods", None, None)
        })
        .await
        .expect("create empty-modalities model");
    assert_eq!(explicit_empty.input_modalities, Some(json!([])));
    assert_eq!(explicit_empty.output_modalities, Some(json!([])));
}

#[tokio::test]
async fn enrich_fills_missing_modalities_without_overwriting_existing() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (_, _, admin) = open_admin(&dir, ModelsDevConfig::disabled(dir.path())).await;
    let server = MockServer::start(Script::new(vec![models_action(
        &["up-mod", "default-mod"],
        vec![
            json!({
                "id": "up-mod",
                "architecture": {
                    "input_modalities": ["text", "image", "audio"],
                    "output_modalities": ["text", "audio"]
                }
            }),
            json!({"id": "default-mod"}),
        ],
    )]));
    let provider = admin
        .create_provider(provider_input(
            "mods-prov",
            &format!("{}/v1", server.base_url),
        ))
        .await
        .expect("create provider");
    let provider_id = provider.provider.id.clone();

    let up = admin
        .create_model(model_input(
            &provider_id,
            "up-mod",
            "up-mod",
            Some(100),
            Some(50),
        ))
        .await
        .expect("create up-mod");
    let def = admin
        .create_model(model_input(
            &provider_id,
            "default-mod",
            "default-mod",
            Some(100),
            Some(50),
        ))
        .await
        .expect("create default-mod");
    admin
        .create_model(CreateModelInput {
            input_modalities: Some(json!(["text"])),
            output_modalities: Some(json!(["text"])),
            ..model_input(&provider_id, "keep-mod", "keep-mod", Some(100), Some(50))
        })
        .await
        .expect("create keep-mod");

    // Simulate legacy rows with NULL modalities.
    for id in [&up.id, &def.id] {
        admin
            .update_model(
                id,
                UpdateModelInput {
                    input_modalities: Some(None),
                    output_modalities: Some(None),
                    ..Default::default()
                },
            )
            .await
            .expect("clear modalities");
    }

    let first = admin.enrich_models().await.expect("enrich");
    assert_eq!(
        first,
        EnrichModelsResult {
            scanned: 3,
            updated: 2
        }
    );
    assert_eq!(server.request_count(), 1);

    let list = admin.list_models(None, None).await.expect("list models");
    let by_name = |name: &str| {
        list.iter()
            .find(|model| model.public_name == name)
            .unwrap_or_else(|| panic!("missing model {name}"))
    };
    assert_eq!(
        by_name("up-mod").input_modalities,
        Some(json!(["text", "image", "audio"]))
    );
    assert_eq!(
        by_name("up-mod").output_modalities,
        Some(json!(["text", "audio"]))
    );
    assert_eq!(
        by_name("default-mod").input_modalities,
        Some(json!(["text", "image"]))
    );
    assert_eq!(
        by_name("default-mod").output_modalities,
        Some(json!(["text"]))
    );
    assert_eq!(by_name("keep-mod").input_modalities, Some(json!(["text"])));
    assert_eq!(by_name("keep-mod").output_modalities, Some(json!(["text"])));

    let second = admin.enrich_models().await.expect("second enrich");
    assert_eq!(
        second,
        EnrichModelsResult {
            scanned: 3,
            updated: 0
        }
    );
    assert_eq!(server.request_count(), 1);
}
