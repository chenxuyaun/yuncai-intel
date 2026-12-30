use crate::anthropic::AnthropicEndpoint;
use crate::catalog::{
    file_mtime, load_catalog_from_disk, resolve_env_path, resolve_env_secret,
    resolve_providers_path, role_key, ConfigUpdatedEvent, ModelCatalogV2, ModelSpec,
    ProviderSpec, RoleTarget,
};
use crate::openai_compat::OpenAiCompatEndpoint;
use crate::policy::{load_policy_from_disk, resolve_policy_path, RuntimePolicy};
use async_trait::async_trait;
use futures_util::StreamExt;
use infra_nats::{NatsBus, SUBJECT_MODELS_CONFIG_UPDATED};
use ports::{ImageGenPort, ImageGenRequest, ImageGenResult, LlmPort, LlmRequest, LlmResponse, ModelRole, PortError};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};
use tokio::sync::RwLock;

const BREAKER_THRESHOLD: u32 = 3;
const BREAKER_COOLDOWN: Duration = Duration::from_secs(30);

#[derive(Default)]
struct BreakerState {
    consecutive_failures: u32,
    open_until: Option<Instant>,
}

impl BreakerState {
    fn is_open(&self) -> bool {
        self.open_until.is_some_and(|until| Instant::now() < until)
    }
    fn record_success(&mut self) {
        self.consecutive_failures = 0;
        self.open_until = None;
    }
    fn record_failure(&mut self) {
        self.consecutive_failures += 1;
        if self.consecutive_failures >= BREAKER_THRESHOLD {
            self.open_until = Some(Instant::now() + BREAKER_COOLDOWN);
        }
    }
}

enum ProviderEndpoint {
    OpenAi(OpenAiCompatEndpoint),
    Anthropic(AnthropicEndpoint),
}

impl ProviderEndpoint {
    fn provider_id(&self) -> &str {
        match self {
            Self::OpenAi(ep) => &ep.provider_id,
            Self::Anthropic(ep) => &ep.provider_id,
        }
    }

    async fn complete(
        &self,
        model_id: &str,
        spec: Option<&ModelSpec>,
        req: &LlmRequest,
    ) -> Result<LlmResponse, PortError> {
        match self {
            Self::OpenAi(ep) => ep.complete(model_id, spec, req).await,
            Self::Anthropic(ep) => ep.complete(model_id, spec, req).await,
        }
    }

    async fn complete_stream(
        &self,
        model_id: &str,
        spec: Option<&ModelSpec>,
        req: &LlmRequest,
        on_delta: &(dyn Fn(String) + Send + Sync),
    ) -> Result<LlmResponse, (PortError, bool)> {
        match self {
            Self::OpenAi(ep) => ep.complete_stream(model_id, spec, req, on_delta).await,
            Self::Anthropic(ep) => ep.complete_stream(model_id, spec, req, on_delta).await,
        }
    }

    async fn generate_image(
        &self,
        model_id: &str,
        req: &ImageGenRequest,
    ) -> Result<ImageGenResult, PortError> {
        match self {
            Self::OpenAi(ep) => ep.generate_image(model_id, req).await,
            Self::Anthropic(_) => Err(PortError::MissingConfig(
                "Anthropic 协议不支持图像生成接口，请改用 OpenAI 兼容生图通道".into(),
            )),
        }
    }
}

struct RegistrySnapshot {
    catalog: ModelCatalogV2,
    policy: RuntimePolicy,
    endpoints: HashMap<String, Arc<ProviderEndpoint>>,
    last_mtime: Option<SystemTime>,
    last_policy_mtime: Option<SystemTime>,
}

impl RegistrySnapshot {
    fn build(root: &Path, catalog: ModelCatalogV2, policy: RuntimePolicy) -> Self {
        let env_path = resolve_env_path(root);
        let mut endpoints = HashMap::new();
        for p in &catalog.providers {
            if !p.enabled || p.base_url.trim().is_empty() {
                continue;
            }
            let key = resolve_env_secret(&env_path, &p.effective_env_key()).unwrap_or_default();
            // Local endpoints (Ollama / ComfyUI) may operate without an API key.
            let is_local = p.base_url.contains("127.0.0.1") || p.base_url.contains("localhost");
            if key.is_empty() && !is_local {
                continue;
            }
            let ep = if p.protocol == "anthropic" {
                AnthropicEndpoint::new(p.id.clone(), p.base_url.clone(), key, p.qps_limit, p.timeout_secs)
                    .map(ProviderEndpoint::Anthropic)
            } else {
                OpenAiCompatEndpoint::new(p.id.clone(), p.base_url.clone(), key, p.qps_limit, p.timeout_secs)
                    .map(ProviderEndpoint::OpenAi)
            };
            if let Ok(built) = ep {
                endpoints.insert(p.id.clone(), Arc::new(built));
            }
        }
        let last_mtime = file_mtime(&resolve_providers_path(root));
        let last_policy_mtime = file_mtime(&resolve_policy_path(root));
        Self {
            catalog,
            policy,
            endpoints,
            last_mtime,
            last_policy_mtime,
        }
    }

    fn resolve_chain(&self, role: ModelRole) -> Vec<(Arc<ProviderEndpoint>, String, Option<ModelSpec>)> {
        let targets: Vec<RoleTarget> = self
            .catalog
            .role_bindings
            .get(role_key(role))
            .cloned()
            .unwrap_or_default();
        let mut out = Vec::new();
        for t in targets {
            let Some(ep) = self.endpoints.get(&t.provider_id) else {
                continue;
            };
            let spec = self
                .catalog
                .providers
                .iter()
                .find(|p| p.id == t.provider_id && p.enabled)
                .and_then(|p| p.models.iter().find(|m| m.id == t.model_id && m.enabled))
                .cloned();
            out.push((ep.clone(), t.model_id, spec));
        }
        // Fallback: if explicit role binding has no ready endpoint, pick default chat/image provider.
        if out.is_empty() {
            let want_purpose = if role == ModelRole::Image { "image" } else { "chat" };
            for p in &self.catalog.providers {
                if !p.enabled {
                    continue;
                }
                if let Some(ep) = self.endpoints.get(&p.id)
                    && let Some(m) = p.models.iter().find(|m| m.enabled && m.purpose == want_purpose)
                {
                    out.push((ep.clone(), m.id.clone(), Some(m.clone())));
                }
            }
        }
        out
    }
}

#[derive(Clone)]
pub struct ModelRouter {
    root: PathBuf,
    state: Arc<RwLock<RegistrySnapshot>>,
    breakers: Arc<RwLock<HashMap<String, BreakerState>>>,
}

impl ModelRouter {
    pub fn from_root(root: PathBuf) -> Self {
        let catalog = load_catalog_from_disk(&root);
        let policy = load_policy_from_disk(&root);
        let snap = RegistrySnapshot::build(&root, catalog, policy);
        Self {
            root,
            state: Arc::new(RwLock::new(snap)),
            breakers: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    pub fn from_env() -> Self {
        Self::from_root(crate::catalog::resolve_workspace_root())
    }

    /// Atomically reloads `.secrets/providers.json`, `.secrets/runtime_policy.json`, and `.env`.
    /// On failure, leaves the previous live snapshot untouched.
    pub async fn reload_from_disk(&self) -> u64 {
        let catalog = load_catalog_from_disk(&self.root);
        let policy = load_policy_from_disk(&self.root);
        let version = catalog.config_version;
        let policy_version = policy.policy_version;
        let next = RegistrySnapshot::build(&self.root, catalog, policy);
        *self.state.write().await = next;
        tracing::info!(config_version = version, policy_version, "model router reloaded catalog & policy snapshot");
        version
    }

    pub async fn policy(&self) -> RuntimePolicy {
        self.state.read().await.policy.clone()
    }

    /// Resolves the configured search/fetch provider by explicit ID (or policy default),
    /// falling back to `provider_key == "deepseek"` for backward compatibility.
    pub async fn active_search_provider_spec(&self, preferred_id: Option<&str>) -> Option<(ProviderSpec, String)> {
        let guard = self.state.read().await;
        let env_path = resolve_env_path(&self.root);
        let target_id = preferred_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| guard.policy.search_provider_id.as_deref());
        let chosen = target_id
            .and_then(|id| {
                guard
                    .catalog
                    .providers
                    .iter()
                    .find(|p| p.enabled && p.id == id)
            })
            .or_else(|| {
                guard
                    .catalog
                    .providers
                    .iter()
                    .find(|p| p.enabled && p.provider_key == "deepseek")
            })?
            .clone();
        let key = resolve_env_secret(&env_path, &chosen.effective_env_key())?;
        Some((chosen, key))
    }

    pub async fn config_version(&self) -> u64 {
        self.state.read().await.catalog.config_version
    }

    pub async fn has_ready_provider(&self, role: ModelRole) -> bool {
        !self.state.read().await.resolve_chain(role).is_empty()
    }

    pub async fn active_provider_spec(&self, provider_key: &str) -> Option<(ProviderSpec, String)> {
        let guard = self.state.read().await;
        let env_path = resolve_env_path(&self.root);
        let p = guard
            .catalog
            .providers
            .iter()
            .find(|p| p.enabled && p.provider_key == provider_key)?
            .clone();
        let key = resolve_env_secret(&env_path, &p.effective_env_key())?;
        Some((p, key))
    }

    /// Spawns background NATS core subscriber (`intel.config.models.updated.v1`)
    /// plus a 30s mtime fallback check so services converge even across NATS disconnects.
    pub fn spawn_hot_reload_watcher(&self, nats: NatsBus) {
        let router_sub = self.clone();
        tokio::spawn(async move {
            match nats.subscribe_core(SUBJECT_MODELS_CONFIG_UPDATED).await {
                Ok(mut sub) => {
                    tracing::info!(subject = SUBJECT_MODELS_CONFIG_UPDATED, "subscribed to live model config updates");
                    while let Some(msg) = sub.next().await {
                        let current = router_sub.config_version().await;
                        match serde_json::from_slice::<ConfigUpdatedEvent>(&msg.payload) {
                            Ok(ev) => {
                                if ev.config_version > current || ev.action == "delete" || ev.action == "policy" {
                                    tracing::info!(
                                        incoming_version = ev.config_version,
                                        action = %ev.action,
                                        changed = ?ev.changed_provider_id,
                                        "reloading model router on NATS config event"
                                    );
                                    router_sub.reload_from_disk().await;
                                }
                            }
                            Err(_) => {
                                router_sub.reload_from_disk().await;
                            }
                        }
                    }
                }
                Err(e) => {
                    tracing::warn!(error = %e, "model config NATS subscribe failed; relying on 30s mtime poll");
                }
            }
        });

        let router_poll = self.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_secs(30));
            tick.tick().await;
            loop {
                tick.tick().await;
                let path = resolve_providers_path(&router_poll.root);
                let disk_mtime = file_mtime(&path);
                let pol_path = resolve_policy_path(&router_poll.root);
                let pol_mtime = file_mtime(&pol_path);
                let (last, last_pol) = {
                    let g = router_poll.state.read().await;
                    (g.last_mtime, g.last_policy_mtime)
                };
                if (disk_mtime != last && disk_mtime.is_some())
                    || (pol_mtime != last_pol && pol_mtime.is_some())
                {
                    router_poll.reload_from_disk().await;
                }
            }
        });
    }

    async fn is_breaker_open(&self, provider_id: &str) -> bool {
        self.breakers
            .read()
            .await
            .get(provider_id)
            .is_some_and(BreakerState::is_open)
    }

    async fn record_ok(&self, provider_id: &str) {
        self.breakers
            .write()
            .await
            .entry(provider_id.to_string())
            .or_default()
            .record_success();
    }

    async fn record_err(&self, provider_id: &str) {
        self.breakers
            .write()
            .await
            .entry(provider_id.to_string())
            .or_default()
            .record_failure();
    }
}

#[async_trait]
impl LlmPort for ModelRouter {
    async fn complete(&self, req: LlmRequest) -> Result<LlmResponse, PortError> {
        let chain = self.state.read().await.resolve_chain(req.role);
        if chain.is_empty() {
            return Err(PortError::MissingConfig(format!(
                "角色 {:?} 未配置可用供应商或 API Key",
                req.role
            )));
        }
        let mut last_err = None;
        for (idx, (ep, model_id, spec)) in chain.iter().enumerate() {
            // Skip open circuit breaker unless this is the very last candidate.
            if self.is_breaker_open(ep.provider_id()).await && idx + 1 < chain.len() {
                tracing::warn!(provider = %ep.provider_id(), model = %model_id, "skipping breaker-open provider");
                continue;
            }
            match ep.complete(model_id, spec.as_ref(), &req).await {
                Ok(mut resp) => {
                    self.record_ok(ep.provider_id()).await;
                    resp.used_fallback = idx > 0;
                    return Ok(resp);
                }
                Err(e) => {
                    self.record_err(ep.provider_id()).await;
                    tracing::warn!(provider = %ep.provider_id(), model = %model_id, error = %e, "LLM candidate failed, trying fallback");
                    last_err = Some(e);
                }
            }
        }
        Err(last_err.unwrap_or_else(|| PortError::Upstream("全部候选模型均失败".into())))
    }

    async fn complete_stream(
        &self,
        req: LlmRequest,
        on_delta: &(dyn Fn(String) + Send + Sync),
    ) -> Result<LlmResponse, PortError> {
        let chain = self.state.read().await.resolve_chain(req.role);
        if chain.is_empty() {
            return Err(PortError::MissingConfig(format!(
                "角色 {:?} 未配置可用供应商或 API Key",
                req.role
            )));
        }
        let mut last_err = None;
        for (idx, (ep, model_id, spec)) in chain.iter().enumerate() {
            if self.is_breaker_open(ep.provider_id()).await && idx + 1 < chain.len() {
                continue;
            }
            match ep.complete_stream(model_id, spec.as_ref(), &req, on_delta).await {
                Ok(mut resp) => {
                    self.record_ok(ep.provider_id()).await;
                    resp.used_fallback = idx > 0;
                    return Ok(resp);
                }
                Err((e, emitted_any)) => {
                    self.record_err(ep.provider_id()).await;
                    if emitted_any {
                        // Never stitch two different models' partial outputs together.
                        return Err(e);
                    }
                    tracing::warn!(provider = %ep.provider_id(), model = %model_id, error = %e, "stream failed before first token, trying fallback");
                    last_err = Some(e);
                }
            }
        }
        Err(last_err.unwrap_or_else(|| PortError::Upstream("全部流式候选模型均失败".into())))
    }
}

#[async_trait]
impl ImageGenPort for ModelRouter {
    async fn generate(&self, req: ImageGenRequest) -> Result<ImageGenResult, PortError> {
        let chain = self.state.read().await.resolve_chain(ModelRole::Image);
        if chain.is_empty() {
            return Err(PortError::MissingConfig(
                "未配置可用生图供应商或 API Key（请在模型中心配置默认生图通道）".into(),
            ));
        }
        let mut last_err = None;
        for (idx, (ep, model_id, _)) in chain.iter().enumerate() {
            if self.is_breaker_open(ep.provider_id()).await && idx + 1 < chain.len() {
                continue;
            }
            match ep.generate_image(model_id, &req).await {
                Ok(res) => {
                    self.record_ok(ep.provider_id()).await;
                    return Ok(res);
                }
                Err(e) => {
                    self.record_err(ep.provider_id()).await;
                    tracing::warn!(provider = %ep.provider_id(), model = %model_id, error = %e, "image gen candidate failed");
                    last_err = Some(e);
                }
            }
        }
        Err(last_err.unwrap_or_else(|| PortError::Upstream("全部生图候选模型均失败".into())))
    }
}
