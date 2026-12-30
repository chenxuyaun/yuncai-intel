use async_trait::async_trait;
use domain_core::SearchHit;
use futures_util::StreamExt;
use infra_ssrf::{build_ssrf_safe_client, validate_target_url};
use ports::{FetchPort, FetchedDocument, LlmPort, LlmRequest, LlmResponse, PortError, SearchPort};
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;

/// Simple monotonic rate-limiter spacing account-level DeepSeek tool requests (default 4.5 QPS).
struct QpsLimiter {
    min_interval: Duration,
    last: Mutex<Instant>,
}

impl QpsLimiter {
    fn new(qps: f64) -> Self {
        let interval = Duration::from_secs_f64((1.0 / qps.max(0.5)).max(0.05));
        Self {
            min_interval: interval,
            last: Mutex::new(Instant::now() - interval),
        }
    }

    async fn acquire(&self) {
        let mut last = self.last.lock().await;
        let elapsed = last.elapsed();
        if elapsed < self.min_interval {
            tokio::time::sleep(self.min_interval - elapsed).await;
        }
        *last = Instant::now();
    }
}

#[derive(Clone)]
pub struct DeepSeekClient {
    api_base: String,
    api_key: String,
    model_flash: String,
    model_pro: String,
    http: reqwest::Client,
    limiter: Arc<QpsLimiter>,
}

impl DeepSeekClient {
    pub fn from_parts(api_base: String, api_key: String, model_flash: String, model_pro: String) -> Result<Self, PortError> {
        if api_key.trim().is_empty() {
            return Err(PortError::MissingConfig("DEEPSEEK_API_KEY 不能为空".into()));
        }
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(120))
            .build()
            .map_err(|e| PortError::Upstream(e.to_string()))?;
        Ok(Self {
            api_base: api_base.trim().trim_end_matches('/').to_string(),
            api_key: api_key.trim().to_string(),
            model_flash,
            model_pro,
            http,
            limiter: Arc::new(QpsLimiter::new(4.5)),
        })
    }

    pub fn from_env() -> Result<Self, PortError> {
        let api_key = std::env::var("DEEPSEEK_API_KEY")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| PortError::MissingConfig("必须配置环境变量 DEEPSEEK_API_KEY".into()))?;
        let api_base = std::env::var("DEEPSEEK_API_BASE")
            .unwrap_or_else(|_| "https://api.deepseek.com".into());
        let model_flash = std::env::var("DEEPSEEK_MODEL").unwrap_or_else(|_| "deepseek-chat".into());
        let model_pro = std::env::var("DEEPSEEK_PRO_MODEL").unwrap_or_else(|_| model_flash.clone());
        Self::from_parts(api_base, api_key, model_flash, model_pro)
    }

    async fn post_with_backoff(&self, url: &str, body: &Value) -> Result<reqwest::Response, PortError> {
        let mut delay = Duration::from_millis(400);
        for attempt in 0..4 {
            self.limiter.acquire().await;
            let resp = self
                .http
                .post(url)
                .bearer_auth(&self.api_key)
                .json(body)
                .send()
                .await
                .map_err(|e| PortError::Upstream(format!("DeepSeek 请求失败：{e}")))?;
            if resp.status().as_u16() == 429 && attempt < 3 {
                tokio::time::sleep(delay).await;
                delay *= 2;
                continue;
            }
            if !resp.status().is_success() {
                let st = resp.status();
                let txt = resp.text().await.unwrap_or_default();
                return Err(PortError::Upstream(format!(
                    "DeepSeek HTTP {st}: {}",
                    txt.chars().take(180).collect::<String>()
                )));
            }
            return Ok(resp);
        }
        Err(PortError::Upstream("DeepSeek 持续返回 429 限流".into()))
    }
}

#[async_trait]
impl SearchPort for DeepSeekClient {
    async fn search(&self, query: &str, count: usize) -> Result<Vec<SearchHit>, PortError> {
        let url = format!("{}/v1/tools/search", self.api_base);
        let body = json!({
            "type": "text",
            "query": query,
            "count": count.clamp(1, 20),
            "need_content": true
        });
        let data: Value = self
            .post_with_backoff(&url, &body)
            .await?
            .json()
            .await
            .map_err(|e| PortError::Upstream(format!("解析 Search JSON 失败：{e}")))?;

        let items = data
            .pointer("/results")
            .or_else(|| data.pointer("/data/results"))
            .or_else(|| data.pointer("/data"))
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();

        Ok(items
            .into_iter()
            .filter_map(|item| {
                let url = item.get("url")?.as_str()?.trim().to_string();
                if url.is_empty() {
                    return None;
                }
                Some(SearchHit {
                    url,
                    title: item.get("title").and_then(|v| v.as_str()).unwrap_or("未命名网页").to_string(),
                    snippet: item.get("snippet").or_else(|| item.get("summary")).and_then(|v| v.as_str()).unwrap_or_default().to_string(),
                    content: item.get("content").and_then(|v| v.as_str()).map(|s| s.to_string()).filter(|s| !s.trim().is_empty()),
                    site_name: item.get("site_name").or_else(|| item.get("source")).and_then(|v| v.as_str()).map(|s| s.to_string()),
                    published_at: item.get("date").or_else(|| item.get("published_at")).and_then(|v| v.as_str()).map(|s| s.to_string()),
                    score: item.get("rerank_score").or_else(|| item.get("score")).and_then(|v| v.as_f64()),
                    provider: "deepseek_search".into(),
                })
            })
            .collect())
    }
}

#[async_trait]
impl FetchPort for DeepSeekClient {
    async fn fetch(&self, url: &str) -> Result<FetchedDocument, PortError> {
        let validated = validate_target_url(url).map_err(PortError::SecurityBlocked)?;
        let fetch_ep = format!("{}/v1/tools/fetch", self.api_base);
        if let Ok(resp) = self.post_with_backoff(&fetch_ep, &json!({ "url": validated.as_str() })).await
            && let Ok(val) = resp.json::<Value>().await
        {
            let content = val
                .get("content")
                .or_else(|| val.pointer("/data/content"))
                .and_then(|v| v.as_str())
                .unwrap_or_default();
            if content.chars().count() >= 40 {
                return Ok(FetchedDocument {
                    canonical_url: validated.to_string(),
                    content_type: "text/markdown".into(),
                    raw_bytes: content.as_bytes().to_vec(),
                    title: val.get("title").or_else(|| val.pointer("/data/title")).and_then(|v| v.as_str()).map(|s| s.to_string()),
                    provider: "deepseek_fetch".into(),
                });
            }
        }
        let client = build_ssrf_safe_client().map_err(|e| PortError::Upstream(e.to_string()))?;
        let resp = client
            .get(validated.clone())
            .send()
            .await
            .map_err(|e| PortError::Upstream(format!("SSRF 安全抓取失败：{e}")))?;
        let ct = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("text/html")
            .to_string();
        let bytes = resp.bytes().await.map_err(|e| PortError::Upstream(e.to_string()))?.to_vec();
        if bytes.len() > 2 * 1024 * 1024 {
            return Err(PortError::SecurityBlocked("响应超过 2MB 上限".into()));
        }
        Ok(FetchedDocument {
            canonical_url: validated.to_string(),
            content_type: ct,
            raw_bytes: bytes,
            title: None,
            provider: "direct_ssrf_safe".into(),
        })
    }
}

#[async_trait]
impl LlmPort for DeepSeekClient {
    async fn complete(&self, req: LlmRequest) -> Result<LlmResponse, PortError> {
        let model = if req.prefer_pro { &self.model_pro } else { &self.model_flash };
        let mut payload = json!({
            "model": model,
            "stream": false,
            "temperature": req.temperature,
            "messages": [
                { "role": "system", "content": req.static_system_prefix },
                { "role": "user", "content": req.user_prompt },
            ]
        });
        if req.json_mode {
            payload["response_format"] = json!({ "type": "json_object" });
        }
        let url = format!("{}/v1/chat/completions", self.api_base);
        let t0 = Instant::now();
        let data: Value = self
            .post_with_backoff(&url, &payload)
            .await?
            .json()
            .await
            .map_err(|e| PortError::Upstream(e.to_string()))?;
        let content = data.pointer("/choices/0/message/content").and_then(|v| v.as_str()).unwrap_or_default().to_string();
        let input_tokens = data.pointer("/usage/prompt_tokens").and_then(|v| v.as_u64()).unwrap_or(0);
        let cached_input_tokens = data.pointer("/usage/prompt_cache_hit_tokens").and_then(|v| v.as_u64()).unwrap_or(0);
        let output_tokens = data.pointer("/usage/completion_tokens").and_then(|v| v.as_u64()).unwrap_or(0);
        let uncached = input_tokens.saturating_sub(cached_input_tokens);
        let cost_usd = (uncached as f64 * 0.15 + cached_input_tokens as f64 * 0.003 + output_tokens as f64 * 0.60) / 1_000_000.0;
        Ok(LlmResponse {
            content,
            provider_id: "prov-deepseek".into(),
            model: model.clone(),
            latency_ms: t0.elapsed().as_millis() as u64,
            input_tokens,
            cached_input_tokens,
            output_tokens,
            cost_usd,
            pricing_unknown: false,
            used_fallback: false,
        })
    }

    async fn complete_stream(
        &self,
        req: LlmRequest,
        on_delta: &(dyn Fn(String) + Send + Sync),
    ) -> Result<LlmResponse, PortError> {
        let model = if req.prefer_pro { &self.model_pro } else { &self.model_flash };
        let payload = json!({
            "model": model,
            "stream": true,
            "stream_options": { "include_usage": true },
            "temperature": req.temperature,
            "messages": [
                { "role": "system", "content": req.static_system_prefix },
                { "role": "user", "content": req.user_prompt },
            ]
        });
        let url = format!("{}/v1/chat/completions", self.api_base);
        let t0 = Instant::now();
        let resp = self.post_with_backoff(&url, &payload).await?;
        let mut stream = resp.bytes_stream();
        let mut buf: Vec<u8> = Vec::new();
        let mut full = String::new();
        let (mut input_tokens, mut cached_input_tokens, mut output_tokens) = (0u64, 0u64, 0u64);

        while let Some(chunk) = stream.next().await {
            let bytes = chunk.map_err(|e| PortError::Upstream(e.to_string()))?;
            buf.extend_from_slice(&bytes);
            while let Some(idx) = buf.iter().position(|&b| b == b'\n') {
                let raw_line: Vec<u8> = buf.drain(..=idx).collect();
                let line = String::from_utf8_lossy(&raw_line).trim().to_string();
                let Some(d) = line.strip_prefix("data:").map(str::trim) else { continue };
                if d.is_empty() || d == "[DONE]" { continue; }
                let Ok(val) = serde_json::from_str::<Value>(d) else { continue };
                if let Some(delta) = val.pointer("/choices/0/delta/content").and_then(|v| v.as_str())
                    && !delta.is_empty()
                {
                    full.push_str(delta);
                    on_delta(delta.to_string());
                }
                if let Some(u) = val.get("usage") {
                    if let Some(pt) = u.get("prompt_tokens").and_then(|v| v.as_u64()) { input_tokens = pt; }
                    if let Some(ct) = u.get("prompt_cache_hit_tokens").and_then(|v| v.as_u64()) { cached_input_tokens = ct; }
                    if let Some(ot) = u.get("completion_tokens").and_then(|v| v.as_u64()) { output_tokens = ot; }
                }
            }
        }
        let uncached = input_tokens.saturating_sub(cached_input_tokens);
        let cost_usd = (uncached as f64 * 0.15 + cached_input_tokens as f64 * 0.003 + output_tokens as f64 * 0.60) / 1_000_000.0;
        Ok(LlmResponse {
            content: full,
            provider_id: "prov-deepseek".into(),
            model: model.clone(),
            latency_ms: t0.elapsed().as_millis() as u64,
            input_tokens,
            cached_input_tokens,
            output_tokens,
            cost_usd,
            pricing_unknown: false,
            used_fallback: false,
        })
    }
}
