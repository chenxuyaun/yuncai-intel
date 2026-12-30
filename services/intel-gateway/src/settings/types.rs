use super::env_store::{mask_secret, read_env_value};
use infra_model_router::{derive_env_key, ModelSpec, ProviderSpec, RoleTarget};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelEntry {
    pub id: String,
    pub name: String,
    pub purpose: String, // "chat" | "image" | "video" | "embedding"
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_usd_per_1m: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached_input_usd_per_1m: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_usd_per_1m: Option<f64>,
}

fn default_true() -> bool {
    true
}

fn default_qps_limit() -> f64 {
    4.5
}

fn default_timeout_secs() -> u64 {
    120
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderEntry {
    pub id: String,
    pub provider_key: String,
    pub display_name: String,
    pub protocol: String,
    pub base_url: String,
    #[serde(default = "default_qps_limit")]
    pub qps_limit: f64,
    #[serde(default = "default_timeout_secs")]
    pub timeout_secs: u64,
    #[serde(default)]
    pub has_key: bool,
    #[serde(default)]
    pub key_hint: Option<String>,
    #[serde(default)]
    pub is_default: bool,
    #[serde(default)]
    pub is_default_image: bool,
    #[serde(default)]
    pub models: Vec<ModelEntry>,
}

impl From<ProviderSpec> for ProviderEntry {
    fn from(spec: ProviderSpec) -> Self {
        let env_name = spec.effective_env_key();
        let secret = read_env_value(&env_name);
        Self {
            id: spec.id,
            provider_key: spec.provider_key,
            display_name: spec.display_name,
            protocol: spec.protocol,
            base_url: spec.base_url,
            qps_limit: spec.qps_limit,
            timeout_secs: spec.timeout_secs,
            has_key: secret.is_some(),
            key_hint: secret.as_deref().map(mask_secret),
            is_default: spec.is_default,
            is_default_image: spec.is_default_image,
            models: spec
                .models
                .into_iter()
                .map(|m| ModelEntry {
                    id: m.id,
                    name: m.name,
                    purpose: m.purpose,
                    enabled: m.enabled,
                    input_usd_per_1m: m.input_usd_per_1m,
                    cached_input_usd_per_1m: m.cached_input_usd_per_1m,
                    output_usd_per_1m: m.output_usd_per_1m,
                })
                .collect(),
        }
    }
}

#[derive(Debug, Serialize)]
pub struct ProviderView {
    pub configured: bool,
    pub key_hint: Option<String>,
    pub base_url: Option<String>,
    pub model: Option<String>,
    pub extra_id_hint: Option<String>,
    pub default_thumb_media_id: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct SettingsView {
    pub env_file_exists: bool,
    pub config_version: u64,
    pub role_bindings: BTreeMap<String, Vec<RoleTarget>>,
    pub deepseek: ProviderView,
    pub muse2api: ProviderView,
    pub wechat: ProviderView,
    pub providers: Vec<ProviderEntry>,
}

#[derive(Debug, Deserialize)]
pub struct SettingsUpdateDto {
    pub group: String, // "deepseek" | "muse2api" | "wechat"
    pub base_url: Option<String>,
    pub api_key: Option<String>,
    pub clear_key: Option<bool>,
    pub model: Option<String>,
    pub app_id: Option<String>,
    pub app_secret: Option<String>,
    pub default_thumb_media_id: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct SaveProviderDto {
    pub provider: ProviderEntry,
    pub api_key: Option<String>,
    pub clear_key: Option<bool>,
}

#[derive(Debug, Deserialize)]
pub struct DeleteProviderDto {
    pub id: String,
}

#[derive(Debug, Deserialize)]
pub struct UpdateRolesDto {
    pub role_bindings: BTreeMap<String, Vec<RoleTarget>>,
}

#[derive(Debug, Deserialize)]
pub struct ProbeProviderDto {
    pub id: Option<String>,
    pub base_url: String,
    pub protocol: String,
    pub api_key: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct SettingsTestDto {
    pub target: String, // "deepseek" | "muse2api" | "wechat"
}

pub(super) fn to_spec(p: ProviderEntry) -> ProviderSpec {
    let env_key = derive_env_key(&p.provider_key, &p.id);
    ProviderSpec {
        id: p.id,
        provider_key: p.provider_key,
        display_name: p.display_name,
        protocol: p.protocol,
        base_url: p.base_url,
        env_key,
        qps_limit: if p.qps_limit.is_finite() { p.qps_limit.clamp(0.1, 100.0) } else { 4.5 },
        timeout_secs: p.timeout_secs.clamp(10, 300),
        enabled: true,
        is_default: p.is_default,
        is_default_image: p.is_default_image,
        models: p
            .models
            .into_iter()
            .map(|m| ModelSpec {
                id: m.id,
                name: m.name,
                purpose: m.purpose,
                enabled: m.enabled,
                input_usd_per_1m: m.input_usd_per_1m,
                cached_input_usd_per_1m: m.cached_input_usd_per_1m,
                output_usd_per_1m: m.output_usd_per_1m,
            })
            .collect(),
    }
}
