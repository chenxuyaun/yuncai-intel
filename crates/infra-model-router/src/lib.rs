pub mod catalog;
pub mod openai_compat;
pub mod pricing;
pub mod router;

pub use catalog::{
    derive_env_key, ensure_default_role_bindings, load_catalog_from_disk, parse_catalog_json,
    read_dotenv_map, resolve_env_path, resolve_env_secret, resolve_providers_path,
    resolve_workspace_root, role_key, save_catalog_atomic, seeded_catalog,
    ConfigUpdatedEvent, ModelCatalogV2, ModelSpec, ProviderSpec, RoleTarget,
    CATALOG_SCHEMA_VERSION,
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
}
