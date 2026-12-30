use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

pub fn resolve_root() -> PathBuf {
    for c in [
        PathBuf::from("."),
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../.."),
    ] {
        if c.join("Cargo.toml").is_file() && c.join("crates").is_dir() {
            return c;
        }
    }
    PathBuf::from(".")
}

pub fn resolve_env_path() -> PathBuf {
    resolve_root().join(".env")
}

pub fn resolve_providers_path() -> PathBuf {
    resolve_root().join(".secrets").join("providers.json")
}

/// Loads key=value pairs from `.env` into the process environment for keys not already set.
pub fn load_dotenv_into_process() {
    let path = resolve_env_path();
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
                // SAFETY: called once at startup before spawning worker threads.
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
    let file_map = read_dotenv_map();
    file_map
        .get(key)
        .filter(|s| !s.trim().is_empty())
        .cloned()
        .or_else(|| std::env::var(key).ok().filter(|s| !s.trim().is_empty()))
}

pub fn read_dotenv_map() -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    let Ok(text) = fs::read_to_string(resolve_env_path()) else {
        return map;
    };
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            let key = k.trim().to_string();
            let val = v.trim().trim_matches('"').trim_matches('\'').to_string();
            if !key.is_empty() {
                map.insert(key, val);
            }
        }
    }
    map
}

pub fn merge_write_dotenv(updates: &[(&str, Option<&str>)]) -> Result<(), String> {
    let path = resolve_env_path();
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
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderEntry {
    pub id: String,
    pub provider_key: String,
    pub display_name: String,
    pub protocol: String, // "openai-compatible" | "anthropic" | "gemini" | "local-workflow"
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

fn env_key_name_for(provider: &ProviderEntry) -> String {
    match provider.provider_key.as_str() {
        "deepseek" => "DEEPSEEK_API_KEY".into(),
        "muse2api" => "MUSE2API_API_KEY".into(),
        _ => {
            let safe: String = provider
                .id
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_uppercase() } else { '_' })
                .collect();
            format!("PROVIDER_KEY_{safe}")
        }
    }
}

pub fn default_providers() -> Vec<ProviderEntry> {
    let ds_key = read_env_value("DEEPSEEK_API_KEY");
    let ds_base = read_env_value("DEEPSEEK_API_BASE").unwrap_or_else(|| "https://api.deepseek.com".into());
    let m_key = read_env_value("MUSE2API_API_KEY");
    let m_base = read_env_value("MUSE2API_BASE_URL").unwrap_or_else(|| "https://muse.yuncai.site/v1".into());
    let m_model = read_env_value("MUSE2API_MODEL").unwrap_or_else(|| "muse-image".into());

    vec![
        ProviderEntry {
            id: "prov-deepseek".into(),
            provider_key: "deepseek".into(),
            display_name: "DeepSeek 官方".into(),
            protocol: "openai-compatible".into(),
            base_url: ds_base,
            has_key: ds_key.is_some(),
            key_hint: ds_key.as_deref().map(mask_secret),
            is_default: true,
            is_default_image: false,
            models: vec![
                ModelEntry { id: "deepseek-chat".into(), name: "DeepSeek-V3".into(), purpose: "chat".into(), enabled: true },
                ModelEntry { id: "deepseek-reasoner".into(), name: "DeepSeek-R1".into(), purpose: "chat".into(), enabled: true },
            ],
        },
        ProviderEntry {
            id: "prov-muse2api".into(),
            provider_key: "muse2api".into(),
            display_name: "Muse2API 生图通道".into(),
            protocol: "openai-compatible".into(),
            base_url: m_base,
            has_key: m_key.is_some(),
            key_hint: m_key.as_deref().map(mask_secret),
            is_default: false,
            is_default_image: true,
            models: vec![ModelEntry { id: m_model, name: "Muse Image".into(), purpose: "image".into(), enabled: true }],
        },
    ]
}

pub fn load_providers() -> Vec<ProviderEntry> {
    let path = resolve_providers_path();
    let mut list: Vec<ProviderEntry> = fs::read_to_string(&path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .filter(|v: &Vec<ProviderEntry>| !v.is_empty())
        .unwrap_or_else(default_providers);

    // Always refresh live key hints from .env / process env (never returns plaintext)
    for p in &mut list {
        let env_name = env_key_name_for(p);
        let secret = read_env_value(&env_name);
        p.has_key = secret.is_some();
        p.key_hint = secret.as_deref().map(mask_secret);
    }
    list
}

pub fn save_providers_catalog(mut list: Vec<ProviderEntry>) -> Result<(), String> {
    let path = resolve_providers_path();
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(|e| format!("创建 .secrets 目录失败：{e}"))?;
    }
    for p in &mut list {
        // Never persist plaintext secrets inside JSON
        let env_name = env_key_name_for(p);
        let secret = read_env_value(&env_name);
        p.has_key = secret.is_some();
        p.key_hint = secret.as_deref().map(mask_secret);
    }
    let json = serde_json::to_string_pretty(&list).map_err(|e| e.to_string())?;
    fs::write(&path, json).map_err(|e| format!("保存 providers.json 失败：{e}"))
}

pub fn get_provider_secret(provider: &ProviderEntry) -> Option<String> {
    read_env_value(&env_key_name_for(provider))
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

pub fn upsert_provider(dto: SaveProviderDto) -> Result<(Vec<ProviderEntry>, String), String> {
    let mut list = load_providers();
    let mut p = dto.provider;
    p.base_url = p.base_url.trim().trim_end_matches('/').to_string();
    p.display_name = p.display_name.trim().to_string();
    if p.display_name.is_empty() || p.base_url.is_empty() {
        return Err("供应商名称与 Base URL 不能为空".into());
    }
    let env_name = env_key_name_for(&p);

    let mut env_updates: Vec<(String, Option<String>)> = Vec::new();
    if dto.clear_key == Some(true) {
        env_updates.push((env_name.clone(), None));
        unsafe {
            std::env::remove_var(&env_name);
        }
    } else if let Some(k) = dto.api_key.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        env_updates.push((env_name.clone(), Some(k.to_string())));
        unsafe {
            std::env::set_var(&env_name, k);
        }
    }

    // Keep default flags mutually exclusive
    if p.is_default {
        for item in &mut list {
            item.is_default = false;
        }
    }
    if p.is_default_image {
        for item in &mut list {
            item.is_default_image = false;
        }
    }

    // Sync canonical env vars for active chat/image providers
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

    if let Some(idx) = list.iter().position(|x| x.id == p.id) {
        list[idx] = p;
    } else {
        list.push(p);
    }
    save_providers_catalog(list)?;
    Ok((load_providers(), "已保存供应商配置与模型目录（密钥仅写 .env，不回显明文）".into()))
}

pub fn delete_provider(id: &str) -> Result<Vec<ProviderEntry>, String> {
    let mut list = load_providers();
    list.retain(|p| p.id != id);
    if !list.is_empty() && !list.iter().any(|p| p.is_default) {
        list[0].is_default = true;
    }
    save_providers_catalog(list)?;
    Ok(load_providers())
}

pub fn build_settings_view() -> SettingsView {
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
        env_file_exists: resolve_env_path().is_file(),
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
        providers: load_providers(),
    }
}
