use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

pub fn resolve_env_path() -> PathBuf {
    for c in [
        PathBuf::from(".env"),
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.env"),
    ] {
        if let Some(parent) = c.parent()
            && parent.join("Cargo.toml").is_file()
        {
            return c;
        }
    }
    PathBuf::from(".env")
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
pub struct SettingsTestDto {
    pub target: String, // "deepseek" | "muse2api" | "wechat"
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
    }
}
