use relay_core::admin::providers::CreateProviderInput;
use relay_core::domain::ApiKeyInput;
use relay_core::secrets::redact::{hint, scrub};
use relay_core::secrets::{seal, unseal, MemorySecretBox, SecretBox};

#[test]
fn seal_unseal_roundtrip() {
    let secret_box = MemorySecretBox::new();
    let master = secret_box.get_or_create_master_key().expect("master key");
    assert_eq!(
        master,
        secret_box
            .get_or_create_master_key()
            .expect("stable master key")
    );
    let plaintext = b"sk-1234567890abcdef";
    let sealed = seal(&master, plaintext).expect("seal");
    assert_ne!(&sealed[1..], plaintext.as_slice());
    let opened = unseal(&master, &sealed).expect("unseal");
    assert_eq!(opened.as_slice(), plaintext.as_slice());
}

#[test]
fn tampering_any_ciphertext_byte_fails() {
    let secret_box = MemorySecretBox::new();
    let master = secret_box.get_or_create_master_key().expect("master key");
    let sealed = seal(&master, b"top-secret-api-key").expect("seal");
    for index in 0..sealed.len() {
        let mut tampered = sealed.clone();
        tampered[index] ^= 0x01;
        assert!(
            unseal(&master, &tampered).is_err(),
            "tampered byte {index} must fail authentication"
        );
    }
    assert!(unseal(&master, &sealed[..5]).is_err());
}

#[test]
fn two_seals_of_same_plaintext_differ() {
    let secret_box = MemorySecretBox::new();
    let master = secret_box.get_or_create_master_key().expect("master key");
    let first = seal(&master, b"same-plaintext").expect("first seal");
    let second = seal(&master, b"same-plaintext").expect("second seal");
    assert_ne!(first, second);
    assert_eq!(
        unseal(&master, &first).expect("first unseal").as_slice(),
        unseal(&master, &second).expect("second unseal").as_slice()
    );
}

#[test]
fn hint_and_scrub_rules() {
    assert_eq!(hint("sk-1234567890abcdef"), "sk-***cdef");
    let rk = format!("rk-{}", "0123456789abcdef".repeat(4));
    assert_eq!(hint(&rk), "rk-0123***cdef");
    assert_eq!(hint("short"), "***rt");
    assert_eq!(hint(""), "***");
    assert_eq!(hint("abcdefghijklmnop"), "abc***mnop");

    let secret = "sk-1234567890abcdef";
    let message = format!("upstream rejected key {secret} while calling api");
    let scrubbed = scrub(&message, &[secret]);
    assert!(scrubbed.contains("sk-***cdef"));
    assert!(!scrubbed.contains(secret));

    let patterns =
        "Authorization: Bearer abcdefghijklmnop token sk-0123456789abcdef rk-0123456789abcdef";
    let none: Vec<String> = Vec::new();
    let scrubbed = scrub(patterns, &none);
    assert!(scrubbed.contains("Bearer ***"));
    assert!(!scrubbed.contains("abcdefghijklmnop"));
    assert!(!scrubbed.contains("sk-0123456789abcdef"));
    assert!(!scrubbed.contains("rk-0123456789abcdef"));
}

#[test]
fn debug_output_redacts_plaintext_keys() {
    let secret = "sk-1234567890abcdef";
    let provider_with_key = CreateProviderInput {
        name: "provider".to_string(),
        base_url: "http://127.0.0.1:9/v1".to_string(),
        enabled: None,
        key_strategy: None,
        timeout_ms: None,
        max_retries: None,
        max_concurrency: None,
        proxy_mode: None,
        proxy_url: None,
        proxy_username: None,
        proxy_password: None,
        api_keys: vec![ApiKeyInput {
            label: "primary".to_string(),
            api_key: secret.to_string(),
            weight: 1,
        }],
    };
    let debug = format!("{provider_with_key:?}");
    assert!(
        !debug.contains(secret),
        "debug leaked plaintext key: {debug}"
    );
    assert!(
        debug.contains("sk-***cdef"),
        "debug should include hint: {debug}"
    );

    let secret_box = MemorySecretBox::new();
    let box_debug = format!("{secret_box:?}");
    assert!(box_debug.contains("REDACTED"));
}
