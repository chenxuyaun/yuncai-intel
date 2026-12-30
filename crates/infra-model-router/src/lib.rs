pub mod anthropic;
pub mod catalog;
pub mod openai_compat;
pub mod policy;
pub mod pricing;
pub mod router;

pub use catalog::{
    derive_env_key, ensure_default_role_bindings, load_catalog_from_disk, parse_catalog_json,
    read_dotenv_map, resolve_env_path, resolve_env_secret, resolve_providers_path,
    resolve_workspace_root, role_key, save_catalog_atomic, seeded_catalog,
    ConfigUpdatedEvent, ModelCatalogV2, ModelSpec, ProviderSpec, RoleTarget,
    CATALOG_SCHEMA_VERSION,
};
pub use policy::{
    load_policy_from_disk, resolve_policy_path, save_policy_atomic, RuntimePolicy,
    POLICY_SCHEMA_VERSION,
};
pub use pricing::compute_token_cost;
pub use router::ModelRouter;

#[cfg(test)]
mod tests {
    use super::*;
    use ports::{LlmPort, LlmRequest, ModelRole};

    #[test]
    fn migrates_legacy_v1_array_to_v2_with_role_bindings() {
        let legacy = r#"[
            {
                "id": "prov-deepseek",
                "provider_key": "deepseek",
                "display_name": "DeepSeek 官方",
                "protocol": "openai-compatible",
                "base_url": "https://api.deepseek.com",
                "is_default": true,
                "is_default_image": false,
                "models": [
                    { "id": "deepseek-chat", "name": "V3", "purpose": "chat", "enabled": true },
                    { "id": "deepseek-reasoner", "name": "R1", "purpose": "chat", "enabled": true }
                ]
            },
            {
                "id": "prov-muse2api",
                "provider_key": "muse2api",
                "display_name": "Muse2API",
                "protocol": "openai-compatible",
                "base_url": "https://muse.yuncai.site/v1",
                "is_default": false,
                "is_default_image": true,
                "models": [
                    { "id": "muse-image", "name": "Muse", "purpose": "image", "enabled": true }
                ]
            }
        ]"#;
        let (cat, migrated) = parse_catalog_json(legacy).expect("migrate v1");
        assert!(migrated);
        assert_eq!(cat.schema_version, CATALOG_SCHEMA_VERSION);
        assert_eq!(cat.providers[0].effective_env_key(), "DEEPSEEK_API_KEY");
        assert_eq!(cat.role_bindings["extract"][0].model_id, "deepseek-chat");
        assert_eq!(cat.role_bindings["verify"][0].model_id, "deepseek-reasoner");
        assert_eq!(cat.role_bindings["verify"][1].model_id, "deepseek-chat");
        assert_eq!(cat.role_bindings["image"][0].model_id, "muse-image");
    }

    #[test]
    fn pricing_returns_honest_unknown_when_unconfigured() {
        let unpriced = ModelSpec {
            id: "custom-model".into(),
            name: "Custom".into(),
            purpose: "chat".into(),
            enabled: true,
            input_usd_per_1m: None,
            cached_input_usd_per_1m: None,
            output_usd_per_1m: None,
        };
        let (cost, unknown) = compute_token_cost(Some(&unpriced), 10_000, 0, 2_000);
        assert_eq!(cost, 0.0);
        assert!(unknown);

        let priced = ModelSpec {
            input_usd_per_1m: Some(1.0),
            cached_input_usd_per_1m: Some(0.1),
            output_usd_per_1m: Some(2.0),
            ..unpriced
        };
        let (cost2, unknown2) = compute_token_cost(Some(&priced), 1_000_000, 500_000, 1_000_000);
        assert!(!unknown2);
        // 0.5M * $1 + 0.5M * $0.1 + 1M * $2 = $2.55
        assert!((cost2 - 2.55).abs() < 1e-9);
    }

    #[tokio::test]
    async fn router_falls_back_to_second_candidate_on_upstream_error() {
        let dir = std::env::temp_dir().join(format!("yuncai-router-test-{}", chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0)));
        std::fs::create_dir_all(dir.join(".secrets")).unwrap();
        // Bind dead primary (port 1) -> mock not needed, unreachable fails immediately -> fallback also checked.
        let cat = ModelCatalogV2 {
            schema_version: 2,
            config_version: 7,
            updated_at: chrono::Utc::now(),
            role_bindings: [(
                "extract".into(),
                vec![
                    RoleTarget { provider_id: "p1".into(), model_id: "m1".into() },
                    RoleTarget { provider_id: "p2".into(), model_id: "m2".into() },
                ],
            )]
            .into_iter()
            .collect(),
            providers: vec![
                ProviderSpec {
                    id: "p1".into(),
                    provider_key: "custom".into(),
                    display_name: "Dead".into(),
                    protocol: "openai-compatible".into(),
                    base_url: "http://127.0.0.1:1".into(),
                    env_key: "TEST_NONE_KEY".into(),
                    qps_limit: 10.0,
                    timeout_secs: 10,
                    enabled: true,
                    is_default: true,
                    is_default_image: false,
                    models: vec![ModelSpec {
                        id: "m1".into(),
                        name: "M1".into(),
                        purpose: "chat".into(),
                        enabled: true,
                        input_usd_per_1m: None,
                        cached_input_usd_per_1m: None,
                        output_usd_per_1m: None,
                    }],
                },
                ProviderSpec {
                    id: "p2".into(),
                    provider_key: "custom".into(),
                    display_name: "Dead2".into(),
                    protocol: "openai-compatible".into(),
                    base_url: "http://127.0.0.1:2".into(),
                    env_key: "TEST_NONE_KEY".into(),
                    qps_limit: 10.0,
                    timeout_secs: 10,
                    enabled: true,
                    is_default: false,
                    is_default_image: false,
                    models: vec![ModelSpec {
                        id: "m2".into(),
                        name: "M2".into(),
                        purpose: "chat".into(),
                        enabled: true,
                        input_usd_per_1m: None,
                        cached_input_usd_per_1m: None,
                        output_usd_per_1m: None,
                    }],
                },
            ],
        };
        save_catalog_atomic(&dir, &cat).unwrap();
        let router = ModelRouter::from_root(dir.clone());
        assert_eq!(router.config_version().await, 7);
        let err = router
            .complete(LlmRequest {
                role: ModelRole::Extract,
                static_system_prefix: "sys".into(),
                user_prompt: "hi".into(),
                temperature: 0.0,
                json_mode: false,
                prefer_pro: false,
            })
            .await
            .expect_err("both dead endpoints should fail");
        // Verifies router tried p1 then fell through to p2 before returning p2's error.
        assert!(err.to_string().contains("[p2]"), "expected fallback error from p2, got: {err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn anthropic_adapter_parses_blocks_and_cache_read_pricing() {
        let spec = ModelSpec {
            id: "claude-3-7-sonnet-latest".into(),
            name: "Claude 3.7 Sonnet".into(),
            purpose: "chat".into(),
            enabled: true,
            input_usd_per_1m: Some(3.0),
            cached_input_usd_per_1m: Some(0.3),
            output_usd_per_1m: Some(15.0),
        };
        let payload = anthropic::AnthropicEndpoint::build_payload(
            &spec.id,
            &LlmRequest {
                role: ModelRole::Draft,
                static_system_prefix: "sys".into(),
                user_prompt: "hello".into(),
                temperature: 0.4,
                json_mode: true,
                prefer_pro: false,
            },
            false,
        );
        assert_eq!(payload["model"], "claude-3-7-sonnet-latest");
        assert!(payload["system"].as_str().unwrap().contains("JSON"));

        let data = serde_json::json!({
            "model": "claude-3-7-sonnet-20250219",
            "content": [
                { "type": "text", "text": "{\"ok\":" },
                { "type": "text", "text": "true}" }
            ],
            "usage": {
                "input_tokens": 500_000,
                "cache_read_input_tokens": 500_000,
                "output_tokens": 100_000
            }
        });
        let resp = anthropic::AnthropicEndpoint::parse_message_response(
            "prov-anthropic",
            &spec.id,
            Some(&spec),
            &data,
            240,
        );
        assert_eq!(resp.content, "{\"ok\":true}");
        assert_eq!(resp.model, "claude-3-7-sonnet-20250219");
        assert_eq!(resp.input_tokens, 1_000_000);
        assert_eq!(resp.cached_input_tokens, 500_000);
        assert!(!resp.pricing_unknown);
        // 0.5M * $3 + 0.5M * $0.3 + 0.1M * $15 = 1.5 + 0.15 + 1.5 = $3.15
        assert!((resp.cost_usd - 3.15).abs() < 1e-9);
    }

    #[test]
    fn raw_byte_sse_buffer_preserves_multibyte_chinese_split_across_chunks() {
        let sse = "data: {\"choices\":[{\"delta\":{\"content\":\"也更难回答的追问\"}}]}\n\n".as_bytes();
        // Split right inside the 3-byte UTF-8 sequence for "难"
        let split_idx = sse.windows(3).position(|w| w == "难".as_bytes()).unwrap() + 1;
        let mut buf: Vec<u8> = Vec::new();
        let mut lines = Vec::new();
        for chunk in [&sse[..split_idx], &sse[split_idx..]] {
            buf.extend_from_slice(chunk);
            while let Some(idx) = buf.iter().position(|&b| b == b'\n') {
                let raw_line: Vec<u8> = buf.drain(..=idx).collect();
                lines.push(String::from_utf8_lossy(&raw_line).trim().to_string());
            }
        }
        assert!(lines[0].contains("也更难回答的追问"));
        assert!(!lines[0].contains('\u{FFFD}'));
    }
}
