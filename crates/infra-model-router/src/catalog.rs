use chrono::{DateTime, Utc};
use ports::ModelRole;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

pub const CATALOG_SCHEMA_VERSION: u32 = 2;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelSpec {
    pub id: String,
    pub name: String,
    #[serde(default = "default_chat_purpose")]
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

fn default_chat_purpose() -> String {
    "chat".into()
}
fn default_true() -> bool {
    true
}
fn default_qps() -> f64 {
    4.5
}
fn default_timeout_secs() -> u64 {
    120
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderSpec {
    pub id: String,
    pub provider_key: String,
    pub display_name: String,
    #[serde(default = "default_openai_protocol")]
    pub protocol: String, // "openai-compatible" | "anthropic" | "gemini" | "local-workflow"
    pub base_url: String,
    #[serde(default)]
    pub env_key: String,
    #[serde(default = "default_qps")]
    pub qps_limit: f64,
    #[serde(default = "default_timeout_secs")]
    pub timeout_secs: u64,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub is_default: bool,
    #[serde(default)]
    pub is_default_image: bool,
    #[serde(default)]
    pub models: Vec<ModelSpec>,
}

fn default_openai_protocol() -> String {
    "openai-compatible".into()
}

impl ProviderSpec {
    pub fn effective_env_key(&self) -> String {
        if !self.env_key.trim().is_empty() {
            return self.env_key.trim().to_string();
        }
        derive_env_key(&self.provider_key, &self.id)
    }
}

pub fn derive_env_key(provider_key: &str, id: &str) -> String {
    match provider_key {
        "deepseek" => "DEEPSEEK_API_KEY".into(),
        "muse2api" => "MUSE2API_API_KEY".into(),
        _ => {
            let safe: String = id
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_uppercase() } else { '_' })
                .collect();
            format!("PROVIDER_KEY_{safe}")
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoleTarget {
    pub provider_id: String,
    pub model_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelCatalogV2 {
    #[serde(default = "default_schema_v2")]
    pub schema_version: u32,
    #[serde(default)]
    pub config_version: u64,
    #[serde(default = "Utc::now")]
    pub updated_at: DateTime<Utc>,
    #[serde(default)]
    pub role_bindings: BTreeMap<String, Vec<RoleTarget>>,
    #[serde(default)]
    pub providers: Vec<ProviderSpec>,
}

fn default_schema_v2() -> u32 {
    CATALOG_SCHEMA_VERSION
}

pub fn role_key(role: ModelRole) -> &'static str {
    match role {
        ModelRole::Extract => "extract",
        ModelRole::Draft => "draft",
        ModelRole::Verify => "verify",
        ModelRole::Assist => "assist",
        ModelRole::Image => "image",
    }
}

/// Ephemeral NATS core notification payload (strictly NO API keys or env values).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConfigUpdatedEvent {
    pub event: String,
    pub config_version: u64,
    pub updated_at: DateTime<Utc>,
    pub changed_provider_id: Option<String>,
    pub action: String, // "upsert" | "delete" | "role_bindings"
}

impl ConfigUpdatedEvent {
    pub fn new(config_version: u64, changed_provider_id: Option<String>, action: &str) -> Self {
        Self {
            event: "models_config_updated".into(),
            config_version,
            updated_at: Utc::now(),
            changed_provider_id,
            action: action.into(),
        }
    }
}

pub fn resolve_workspace_root() -> PathBuf {
    if let Ok(cwd) = std::env::current_dir()
        && cwd.join("Cargo.toml").is_file()
        && cwd.join("crates").is_dir()
    {
        return cwd;
    }
    let from_manifest = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    if from_manifest.join("Cargo.toml").is_file() && from_manifest.join("crates").is_dir() {
        return from_manifest;
    }
    PathBuf::from(".")
}

pub fn resolve_env_path(root: &Path) -> PathBuf {
    root.join(".env")
}

pub fn resolve_providers_path(root: &Path) -> PathBuf {
    root.join(".secrets").join("providers.json")
}

pub fn read_dotenv_map(env_path: &Path) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    let Ok(text) = fs::read_to_string(env_path) else {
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

/// Reads secret value from `.env` first (hot-reloaded safely without mutating global process env),
/// falling back to the process environment snapshot.
pub fn resolve_env_secret(env_path: &Path, key: &str) -> Option<String> {
    let file_map = read_dotenv_map(env_path);
    file_map
        .get(key)
        .filter(|s| !s.trim().is_empty())
        .cloned()
        .or_else(|| std::env::var(key).ok().filter(|s| !s.trim().is_empty()))
}

pub fn seeded_catalog(env_path: &Path) -> ModelCatalogV2 {
    let ds_base = resolve_env_secret(env_path, "DEEPSEEK_API_BASE")
        .unwrap_or_else(|| "https://api.deepseek.com".into());
    let ds_model = resolve_env_secret(env_path, "DEEPSEEK_MODEL")
        .unwrap_or_else(|| "deepseek-chat".into());
    let m_base = resolve_env_secret(env_path, "MUSE2API_BASE_URL")
        .unwrap_or_else(|| "https://muse.yuncai.site/v1".into());
    let m_model = resolve_env_secret(env_path, "MUSE2API_MODEL")
        .unwrap_or_else(|| "muse-image".into());

    let providers = vec![
        ProviderSpec {
            id: "prov-deepseek".into(),
            provider_key: "deepseek".into(),
            display_name: "DeepSeek 官方".into(),
            protocol: "openai-compatible".into(),
            base_url: ds_base,
            env_key: "DEEPSEEK_API_KEY".into(),
            qps_limit: 4.5,
            timeout_secs: 120,
            enabled: true,
            is_default: true,
            is_default_image: false,
            models: vec![
                ModelSpec {
                    id: ds_model.clone(),
                    name: "DeepSeek-V3".into(),
                    purpose: "chat".into(),
                    enabled: true,
                    input_usd_per_1m: Some(0.27),
                    cached_input_usd_per_1m: Some(0.07),
                    output_usd_per_1m: Some(1.10),
                },
                ModelSpec {
                    id: "deepseek-reasoner".into(),
                    name: "DeepSeek-R1".into(),
                    purpose: "chat".into(),
                    enabled: true,
                    input_usd_per_1m: Some(0.55),
                    cached_input_usd_per_1m: Some(0.14),
                    output_usd_per_1m: Some(2.19),
                },
            ],
        },
        ProviderSpec {
            id: "prov-muse2api".into(),
            provider_key: "muse2api".into(),
            display_name: "Muse2API 生图通道".into(),
            protocol: "openai-compatible".into(),
            base_url: m_base,
            env_key: "MUSE2API_API_KEY".into(),
            qps_limit: 2.0,
            timeout_secs: 90,
            enabled: true,
            is_default: false,
            is_default_image: true,
            models: vec![ModelSpec {
                id: m_model.clone(),
                name: "Muse Image".into(),
                purpose: "image".into(),
                enabled: true,
                input_usd_per_1m: None,
                cached_input_usd_per_1m: None,
                output_usd_per_1m: None,
            }],
        },
    ];

    let mut catalog = ModelCatalogV2 {
        schema_version: CATALOG_SCHEMA_VERSION,
        config_version: 1,
        updated_at: Utc::now(),
        role_bindings: BTreeMap::new(),
        providers,
    };
    ensure_default_role_bindings(&mut catalog);
    catalog
}

/// Fills missing role bindings from default/enabled chat & image providers.
pub fn ensure_default_role_bindings(catalog: &mut ModelCatalogV2) {
    let default_chat = catalog
        .providers
        .iter()
        .find(|p| p.enabled && p.is_default)
        .or_else(|| catalog.providers.iter().find(|p| p.enabled && p.models.iter().any(|m| m.enabled && m.purpose == "chat")));

    let default_chat_target = default_chat.and_then(|p| {
        p.models
            .iter()
            .find(|m| m.enabled && m.purpose == "chat")
            .map(|m| RoleTarget {
                provider_id: p.id.clone(),
                model_id: m.id.clone(),
            })
    });

    let reasoner_target = catalog.providers.iter().find_map(|p| {
        if !p.enabled {
            return None;
        }
        p.models
            .iter()
            .find(|m| m.enabled && m.purpose == "chat" && m.id.contains("reasoner"))
            .map(|m| RoleTarget {
                provider_id: p.id.clone(),
                model_id: m.id.clone(),
            })
    });

    let default_image_target = catalog
        .providers
        .iter()
        .find(|p| p.enabled && p.is_default_image)
        .or_else(|| catalog.providers.iter().find(|p| p.enabled && p.models.iter().any(|m| m.enabled && m.purpose == "image")))
        .and_then(|p| {
            p.models
                .iter()
                .find(|m| m.enabled && m.purpose == "image")
                .map(|m| RoleTarget {
                    provider_id: p.id.clone(),
                    model_id: m.id.clone(),
                })
        });

    for key in ["extract", "draft", "assist"] {
        if !catalog.role_bindings.get(key).is_some_and(|v| !v.is_empty())
            && let Some(t) = default_chat_target.clone()
        {
            catalog.role_bindings.insert(key.into(), vec![t]);
        }
    }
    if !catalog.role_bindings.get("verify").is_some_and(|v| !v.is_empty()) {
        let mut chain = Vec::new();
        if let Some(r) = reasoner_target {
            chain.push(r);
        }
        if let Some(c) = default_chat_target
            && !chain.contains(&c)
        {
            chain.push(c);
        }
        if !chain.is_empty() {
            catalog.role_bindings.insert("verify".into(), chain);
        }
    }
    if !catalog.role_bindings.get("image").is_some_and(|v| !v.is_empty())
        && let Some(img) = default_image_target
    {
        catalog.role_bindings.insert("image".into(), vec![img]);
    }
}

/// Parses either legacy v1 JSON array (`Vec<ProviderSpec>`) or v2 object (`ModelCatalogV2`).
pub fn parse_catalog_json(raw: &str) -> Result<(ModelCatalogV2, bool), String> {
    let trimmed = raw.trim();
    if trimmed.starts_with('[') {
        let mut providers: Vec<ProviderSpec> =
            serde_json::from_str(trimmed).map_err(|e| format!("解析旧版 providers.json 失败：{e}"))?;
        for p in &mut providers {
            if p.env_key.trim().is_empty() {
                p.env_key = derive_env_key(&p.provider_key, &p.id);
            }
        }
        let mut cat = ModelCatalogV2 {
            schema_version: CATALOG_SCHEMA_VERSION,
            config_version: 1,
            updated_at: Utc::now(),
            role_bindings: BTreeMap::new(),
            providers,
        };
        ensure_default_role_bindings(&mut cat);
        return Ok((cat, true));
    }
    let mut cat: ModelCatalogV2 =
        serde_json::from_str(trimmed).map_err(|e| format!("解析 providers.json v2 失败：{e}"))?;
    let mut migrated = false;
    if cat.schema_version < CATALOG_SCHEMA_VERSION {
        cat.schema_version = CATALOG_SCHEMA_VERSION;
        migrated = true;
    }
    for p in &mut cat.providers {
        if p.env_key.trim().is_empty() {
            p.env_key = derive_env_key(&p.provider_key, &p.id);
            migrated = true;
        }
    }
    let before = cat.role_bindings.len();
    ensure_default_role_bindings(&mut cat);
    if cat.role_bindings.len() != before {
        migrated = true;
    }
    Ok((cat, migrated))
}

pub fn load_catalog_from_disk(root: &Path) -> ModelCatalogV2 {
    let providers_path = resolve_providers_path(root);
    let env_path = resolve_env_path(root);
    if let Ok(raw) = fs::read_to_string(&providers_path)
        && let Ok((cat, _)) = parse_catalog_json(&raw)
    {
        return cat;
    }
    seeded_catalog(&env_path)
}

/// Atomic temp-file write + fsync + rename so concurrent readers never observe partial JSON.
pub fn save_catalog_atomic(root: &Path, catalog: &ModelCatalogV2) -> Result<(), String> {
    let path = resolve_providers_path(root);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("创建 .secrets 目录失败：{e}"))?;
    }
    let json = serde_json::to_string_pretty(catalog).map_err(|e| e.to_string())?;
    let tmp = path.with_extension("json.tmp");
    {
        use std::io::Write;
        let mut f = fs::File::create(&tmp).map_err(|e| format!("创建临时配置失败：{e}"))?;
        f.write_all(json.as_bytes()).map_err(|e| format!("写入临时配置失败：{e}"))?;
        let _ = f.sync_all();
    }
    if path.exists() {
        // Windows rename does not always overwrite existing files cleanly across filesystems,
        // though same-dir rename works on NTFS; fall back to replace if needed.
        if fs::rename(&tmp, &path).is_err() {
            fs::remove_file(&path).map_err(|e| format!("替换旧配置失败：{e}"))?;
            fs::rename(&tmp, &path).map_err(|e| format!("重命名新配置失败：{e}"))?;
        }
    } else {
        fs::rename(&tmp, &path).map_err(|e| format!("落盘新配置失败：{e}"))?;
    }
    Ok(())
}

pub fn file_mtime(path: &Path) -> Option<SystemTime> {
    fs::metadata(path).ok().and_then(|m| m.modified().ok())
}
