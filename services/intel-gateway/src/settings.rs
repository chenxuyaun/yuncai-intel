use infra_model_router::{
    derive_env_key, ensure_default_role_bindings, load_catalog_from_disk, resolve_env_path,
    resolve_env_secret, resolve_workspace_root, save_catalog_atomic, ModelCatalogV2, ModelSpec,
    ProviderSpec, RoleTarget,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

pub fn resolve_root() -> PathBuf {
    resolve_workspace_root()
}

pub fn resolve_dotenv_path() -> PathBuf {
    resolve_env_path(&resolve_root())
}

/// Loads non-empty `.env` entries into process env once at startup (before spawning worker threads).
pub fn load_dotenv_into_process() {
    let path = resolve_dotenv_path();
    let Ok(text) = fs::read_to_string(&path) else {
        return;
    };
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            let key = k.trim();
            let val = v.trim().trim_matches('"').trim_matches('\'');
            if !key.is_empty() && std::env::var_os(key).is_none() && !val.is_empty() {
                // SAFETY: called strictly once at process boot before Tokio workers start.
                unsafe {
                    std::env::set_var(key, val);
                }
            }
        }
    }
}

pub fn mask_secret(raw: &str) -> String {
    let t = raw.trim();
    if t.is_empty() {
        return String::new();
    }
    if t.chars().count() <= 8 {
        return "••••".into();
    }
    let prefix: String = t.chars().take(4).collect();
    let suffix: String = t.chars().rev().take(4).collect::<Vec<_>>().into_iter().rev().collect();
    format!("{prefix}••••{suffix}")
}

pub fn read_env_value(key: &str) -> Option<String> {
    resolve_env_secret(&resolve_dotenv_path(), key)
}

pub fn merge_write_dotenv(updates: &[(&str, Option<&str>)]) -> Result<(), String> {
    let path = resolve_dotenv_path();
    let existing = fs::read_to_string(&path).unwrap_or_default();
    let mut pending: BTreeMap<String, Option<String>> = BTreeMap::new();
    for (k, v) in updates {
        pending.insert((*k).to_string(), v.map(|s| s.to_string()));
    }

    let mut out_lines = Vec::new();
    for raw in existing.lines() {
        let trimmed = raw.trim();
        if !trimmed.is_empty()
            && !trimmed.starts_with('#')
            && let Some((k, _)) = trimmed.split_once('=')
        {
            let key = k.trim();
            if let Some(new_val) = pending.remove(key) {
                if let Some(v) = new_val {
                    out_lines.push(format!("{key}={v}"));
                }
                continue;
            }
        }
        out_lines.push(raw.to_string());
    }
    for (k, v) in pending {
        if let Some(val) = v {
            out_lines.push(format!("{k}={val}"));
        }
    }
    let mut content = out_lines.join("\n");
    if !content.is_empty() {
        content.push('\n');
    }
    fs::write(&path, content).map_err(|e| format!("写入 .env 失败：{e}"))
}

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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderEntry {
    pub id: String,
    pub provider_key: String,
    pub display_name: String,
    pub protocol: String,
    pub base_url: String,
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

pub fn load_catalog() -> ModelCatalogV2 {
    load_catalog_from_disk(&resolve_root())
}

pub fn load_providers() -> Vec<ProviderEntry> {
    load_catalog()
        .providers
        .into_iter()
        .map(ProviderEntry::from)
        .collect()
}

pub fn get_provider_secret(provider: &ProviderEntry) -> Option<String> {
    let env_key = derive_env_key(&provider.provider_key, &provider.id);
    read_env_value(&env_key)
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

fn to_spec(p: ProviderEntry) -> ProviderSpec {
    let env_key = derive_env_key(&p.provider_key, &p.id);
    ProviderSpec {
        id: p.id,
        provider_key: p.provider_key,
        display_name: p.display_name,
        protocol: p.protocol,
        base_url: p.base_url,
        env_key,
        qps_limit: 4.5,
        timeout_secs: 120,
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

pub fn upsert_provider(dto: SaveProviderDto) -> Result<(Vec<ProviderEntry>, u64, String), String> {
    let root = resolve_root();
    let mut catalog = load_catalog_from_disk(&root);
    let mut p = dto.provider;
    p.base_url = p.base_url.trim().trim_end_matches('/').to_string();
    p.display_name = p.display_name.trim().to_string();
    if p.display_name.is_empty() || p.base_url.is_empty() {
        return Err("供应商名称与 Base URL 不能为空".into());
    }
    let env_name = derive_env_key(&p.provider_key, &p.id);

    let mut env_updates: Vec<(String, Option<String>)> = Vec::new();
    if dto.clear_key == Some(true) {
        env_updates.push((env_name.clone(), None));
    } else if let Some(k) = dto.api_key.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        env_updates.push((env_name.clone(), Some(k.to_string())));
    }

    if p.is_default {
        for item in &mut catalog.providers {
            item.is_default = false;
        }
    }
    if p.is_default_image {
        for item in &mut catalog.providers {
            item.is_default_image = false;
        }
    }

    if p.provider_key == "deepseek" {
        env_updates.push(("DEEPSEEK_API_BASE".into(), Some(p.base_url.clone())));
        if let Some(m) = p.models.iter().find(|m| m.enabled && m.purpose == "chat") {
            env_updates.push(("DEEPSEEK_MODEL".into(), Some(m.id.clone())));
        }
    }
    if p.is_default_image || p.provider_key == "muse2api" {
        env_updates.push(("MUSE2API_BASE_URL".into(), Some(p.base_url.clone())));
        if let Some(m) = p.models.iter().find(|m| m.enabled && m.purpose == "image") {
            env_updates.push(("MUSE2API_MODEL".into(), Some(m.id.clone())));
        }
        if dto.clear_key == Some(true) {
            env_updates.push(("MUSE2API_API_KEY".into(), None));
        } else if let Some(k) = dto.api_key.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            env_updates.push(("MUSE2API_API_KEY".into(), Some(k.to_string())));
        } else if let Some(existing_k) = read_env_value(&env_name) {
            env_updates.push(("MUSE2API_API_KEY".into(), Some(existing_k)));
        }
    }

    let refs: Vec<(&str, Option<&str>)> = env_updates
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_deref()))
        .collect();
    if !refs.is_empty() {
        merge_write_dotenv(&refs)?;
    }

    let spec = to_spec(p);
    let was_default = spec.is_default;
    let was_default_image = spec.is_default_image;
    let first_chat = spec
        .models
        .iter()
        .find(|m| m.enabled && m.purpose == "chat")
        .map(|m| RoleTarget {
            provider_id: spec.id.clone(),
            model_id: m.id.clone(),
        });
    let first_image = spec
        .models
        .iter()
        .find(|m| m.enabled && m.purpose == "image")
        .map(|m| RoleTarget {
            provider_id: spec.id.clone(),
            model_id: m.id.clone(),
        });

    if let Some(idx) = catalog.providers.iter().position(|x| x.id == spec.id) {
        catalog.providers[idx] = spec;
    } else {
        catalog.providers.push(spec);
    }

    // Keep default role bindings synced when user explicitly marks default chat / image provider.
    if was_default
        && let Some(t) = first_chat
    {
        for role in ["extract", "draft", "assist"] {
            catalog.role_bindings.insert(role.into(), vec![t.clone()]);
        }
    }
    if was_default_image
        && let Some(img) = first_image
    {
        catalog.role_bindings.insert("image".into(), vec![img]);
    }
    ensure_default_role_bindings(&mut catalog);

    catalog.config_version = catalog.config_version.saturating_add(1);
    catalog.updated_at = chrono::Utc::now();
    save_catalog_atomic(&root, &catalog)?;
    let ver = catalog.config_version;
    Ok((
        load_providers(),
        ver,
        "已保存供应商配置与模型目录（密钥仅写 .env，已广播跨服务热更新）".into(),
    ))
}

pub fn delete_provider(id: &str) -> Result<(Vec<ProviderEntry>, u64), String> {
    let root = resolve_root();
    let mut catalog = load_catalog_from_disk(&root);
    let removed = catalog.providers.iter().find(|p| p.id == id).cloned();
    catalog.providers.retain(|p| p.id != id);
    if let Some(rem) = removed {
        let env_name = rem.effective_env_key();
        let mut updates: Vec<(&str, Option<&str>)> = Vec::new();
        if rem.provider_key == "muse2api" || rem.is_default_image {
            updates.push(("MUSE2API_API_KEY", None));
            updates.push(("MUSE2API_BASE_URL", None));
        }
        if rem.provider_key == "deepseek" {
            updates.push(("DEEPSEEK_API_KEY", None));
        } else if env_name.starts_with("PROVIDER_KEY_") {
            // Keep env update scoped to the custom provider's derived key.
            let _ = merge_write_dotenv(&[(env_name.as_str(), None)]);
        }
        if !updates.is_empty() {
            let _ = merge_write_dotenv(&updates);
        }
    }
    // Strip dangling role bindings referencing the deleted provider.
    for chain in catalog.role_bindings.values_mut() {
        chain.retain(|t| t.provider_id != id);
    }
    if !catalog.providers.is_empty() && !catalog.providers.iter().any(|p| p.is_default) {
        catalog.providers[0].is_default = true;
    }
    ensure_default_role_bindings(&mut catalog);
    catalog.config_version = catalog.config_version.saturating_add(1);
    catalog.updated_at = chrono::Utc::now();
    save_catalog_atomic(&root, &catalog)?;
    let ver = catalog.config_version;
    Ok((load_providers(), ver))
}

pub fn update_role_bindings(
    bindings: BTreeMap<String, Vec<RoleTarget>>,
) -> Result<(ModelCatalogV2, u64), String> {
    let root = resolve_root();
    let mut catalog = load_catalog_from_disk(&root);
    let valid_roles = ["extract", "draft", "verify", "assist", "image"];
    for (role, chain) in bindings {
        if !valid_roles.contains(&role.as_str()) {
            return Err(format!("未知能力角色：{role}"));
        }
        for target in &chain {
            let ok = catalog
                .providers
                .iter()
                .any(|p| p.id == target.provider_id && p.models.iter().any(|m| m.id == target.model_id));
            if !ok {
                return Err(format!("角色 {role} 引用了不存在的模型：{}/{}", target.provider_id, target.model_id));
            }
        }
        catalog.role_bindings.insert(role, chain);
    }
    catalog.config_version = catalog.config_version.saturating_add(1);
    catalog.updated_at = chrono::Utc::now();
    save_catalog_atomic(&root, &catalog)?;
    let ver = catalog.config_version;
    Ok((catalog, ver))
}

pub fn bump_catalog_version() -> Result<u64, String> {
    let root = resolve_root();
    let mut catalog = load_catalog_from_disk(&root);
    catalog.config_version = catalog.config_version.saturating_add(1);
    catalog.updated_at = chrono::Utc::now();
    save_catalog_atomic(&root, &catalog)?;
    Ok(catalog.config_version)
}

pub fn build_settings_view() -> SettingsView {
    let catalog = load_catalog();
    let ds_key = read_env_value("DEEPSEEK_API_KEY");
    let ds_base = read_env_value("DEEPSEEK_API_BASE").or_else(|| Some("https://api.deepseek.com".into()));
    let ds_model = read_env_value("DEEPSEEK_MODEL").or_else(|| Some("deepseek-chat".into()));

    let m_base = read_env_value("MUSE2API_BASE_URL");
    let m_key = read_env_value("MUSE2API_API_KEY");
    let m_model = read_env_value("MUSE2API_MODEL").or_else(|| Some("muse-image".into()));

    let wx_id = read_env_value("WECHAT_APP_ID");
    let wx_sec = read_env_value("WECHAT_APP_SECRET");
    let wx_thumb = read_env_value("WECHAT_DEFAULT_THUMB_MEDIA_ID");

    SettingsView {
        env_file_exists: resolve_dotenv_path().is_file(),
        config_version: catalog.config_version,
        role_bindings: catalog.role_bindings,
        deepseek: ProviderView {
            configured: ds_key.is_some(),
            key_hint: ds_key.as_deref().map(mask_secret),
            base_url: ds_base,
            model: ds_model,
            extra_id_hint: None,
            default_thumb_media_id: None,
        },
        muse2api: ProviderView {
            configured: m_base.is_some() && m_key.is_some(),
            key_hint: m_key.as_deref().map(mask_secret),
            base_url: m_base,
            model: m_model,
            extra_id_hint: None,
            default_thumb_media_id: None,
        },
        wechat: ProviderView {
            configured: wx_id.is_some() && wx_sec.is_some(),
            key_hint: wx_sec.as_deref().map(mask_secret),
            base_url: None,
            model: None,
            extra_id_hint: wx_id.as_deref().map(mask_secret),
            default_thumb_media_id: wx_thumb,
        },
        providers: catalog.providers.into_iter().map(ProviderEntry::from).collect(),
    }
}
