use infra_model_router::{resolve_env_path, resolve_env_secret, resolve_workspace_root};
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
