use crate::catalog::ModelSpec;
use crate::openai_compat::QpsLimiter;
use crate::pricing::compute_token_cost;
use futures_util::StreamExt;
use ports::{LlmRequest, LlmResponse, PortError};
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::{Duration, Instant};

const ANTHROPIC_VERSION: &str = "2023-06-01";
const DEFAULT_MAX_TOKENS: u32 = 4096;

pub struct AnthropicEndpoint {
    pub provider_id: String,
    pub base_url: String,
    pub api_key: String,
    pub http: reqwest::Client,
    pub limiter: Arc<QpsLimiter>,
}

impl AnthropicEndpoint {
    pub fn new(
        provider_id: String,
        base_url: String,
        api_key: String,
        qps_limit: f64,
        timeout_secs: u64,
    ) -> Result<Self, PortError> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(timeout_secs.clamp(10, 300)))
            .build()
            .map_err(|e| PortError::Upstream(e.to_string()))?;
        Ok(Self {
            provider_id,
            base_url: base_url.trim().trim_end_matches('/').to_string(),
            api_key: api_key.trim().to_string(),
            http,
            limiter: Arc::new(QpsLimiter::new(qps_limit)),
        })
    }

    fn messages_url(&self) -> String {
        if self.base_url.ends_with("/v1") {
            format!("{}/messages", self.base_url)
        } else {
            format!("{}/v1/messages", self.base_url)
        }
    }

    async fn post_with_retry(&self, body: &Value) -> Result<reqwest::Response, PortError> {
        let url = self.messages_url();
        let mut delay = Duration::from_millis(400);
        for attempt in 0..3 {
            self.limiter.acquire().await;
            let resp = self
                .http
                .post(&url)
                .header("x-api-key", &self.api_key)
                .header("anthropic-version", ANTHROPIC_VERSION)
                .json(body)
                .send()
                .await
                .map_err(|e| PortError::Upstream(format!("[{}] Anthropic 请求失败：{e}", self.provider_id)))?;
            let status = resp.status().as_u16();
            if status == 429 && attempt < 2 {
                tokio::time::sleep(delay).await;
                delay *= 2;
                continue;
            }
            if !resp.status().is_success() {
                let txt = resp.text().await.unwrap_or_default();
                let short: String = txt.chars().take(180).collect();
                return Err(PortError::Upstream(format!(
                    "[{}] Anthropic HTTP {status}: {short}",
                    self.provider_id
                )));
            }
            return Ok(resp);
        }
        Err(PortError::Upstream(format!("[{}] Anthropic 持续返回 429 限流", self.provider_id)))
    }

    pub fn build_payload(model_id: &str, req: &LlmRequest, stream: bool) -> Value {
        let system_text = if req.json_mode {
            format!(
                "{}\n\n请只输出严格合法的 JSON 对象，不要附加 Markdown 代码块或说明文字。",
                req.static_system_prefix
            )
        } else {
            req.static_system_prefix.clone()
        };
        json!({
            "model": model_id,
            "max_tokens": DEFAULT_MAX_TOKENS,
            "stream": stream,
            "temperature": req.temperature,
            "system": system_text,
            "messages": [
                { "role": "user", "content": req.user_prompt }
            ]
        })
    }

    pub fn parse_message_response(
        provider_id: &str,
        fallback_model: &str,
        model_spec: Option<&ModelSpec>,
        data: &Value,
        latency_ms: u64,
    ) -> LlmResponse {
        let content = data
            .get("content")
            .and_then(|v| v.as_array())
            .map(|blocks| {
                blocks
                    .iter()
                    .filter(|b| b.get("type").and_then(|t| t.as_str()) == Some("text"))
                    .filter_map(|b| b.get("text").and_then(|t| t.as_str()))
                    .collect::<Vec<_>>()
                    .join("")
            })
            .unwrap_or_default();
        let returned_model = data
            .get("model")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(fallback_model)
            .to_string();
        let uncached_in = data.pointer("/usage/input_tokens").and_then(|v| v.as_u64()).unwrap_or(0);
        let cache_read = data
            .pointer("/usage/cache_read_input_tokens")
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        let input_tokens = uncached_in.saturating_add(cache_read);
        let output_tokens = data.pointer("/usage/output_tokens").and_then(|v| v.as_u64()).unwrap_or(0);
        let (cost_usd, pricing_unknown) =
            compute_token_cost(model_spec, input_tokens, cache_read, output_tokens);

        LlmResponse {
            content,
            provider_id: provider_id.to_string(),
            model: returned_model,
            latency_ms,
            input_tokens,
            cached_input_tokens: cache_read,
            output_tokens,
            cost_usd,
            pricing_unknown,
            used_fallback: false,
        }
    }

    pub async fn complete(
        &self,
        model_id: &str,
        model_spec: Option<&ModelSpec>,
        req: &LlmRequest,
    ) -> Result<LlmResponse, PortError> {
        let t0 = Instant::now();
        let payload = Self::build_payload(model_id, req, false);
        let data: Value = self
            .post_with_retry(&payload)
            .await?
            .json()
            .await
            .map_err(|e| PortError::Upstream(format!("[{}] 解析 Anthropic 响应失败：{e}", self.provider_id)))?;
        Ok(Self::parse_message_response(
            &self.provider_id,
            model_id,
            model_spec,
            &data,
            t0.elapsed().as_millis() as u64,
        ))
    }

    /// Streams Anthropic SSE events (`content_block_delta` / `message_start` / `message_delta`).
    /// Returns `(Err, emitted_any)` so the router falls back only before the first token is sent.
    pub async fn complete_stream(
        &self,
        model_id: &str,
        model_spec: Option<&ModelSpec>,
        req: &LlmRequest,
        on_delta: &(dyn Fn(String) + Send + Sync),
    ) -> Result<LlmResponse, (PortError, bool)> {
        let t0 = Instant::now();
        let payload = Self::build_payload(model_id, req, true);
        let resp = self.post_with_retry(&payload).await.map_err(|e| (e, false))?;
        let mut stream = resp.bytes_stream();
        let mut buf: Vec<u8> = Vec::new();
        let mut full = String::new();
        let mut emitted_any = false;
        let mut returned_model = model_id.to_string();
        let (mut uncached_in, mut cache_read, mut output_tokens) = (0u64, 0u64, 0u64);

        while let Some(chunk) = stream.next().await {
            let bytes = chunk.map_err(|e| (PortError::Upstream(e.to_string()), emitted_any))?;
            // Buffer raw bytes until `\n` so multi-byte UTF-8 chars split across TCP chunks never turn into U+FFFD.
            buf.extend_from_slice(&bytes);
            while let Some(idx) = buf.iter().position(|&b| b == b'\n') {
                let raw_line: Vec<u8> = buf.drain(..=idx).collect();
                let line = String::from_utf8_lossy(&raw_line).trim().to_string();
                let Some(d) = line.strip_prefix("data:").map(str::trim) else {
                    continue;
                };
                if d.is_empty() {
                    continue;
                }
                let Ok(val) = serde_json::from_str::<Value>(d) else {
                    continue;
                };
                match val.get("type").and_then(|v| v.as_str()).unwrap_or_default() {
                    "message_start" => {
                        if let Some(m) = val.pointer("/message/model").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
                            returned_model = m.to_string();
                        }
                        if let Some(pt) = val.pointer("/message/usage/input_tokens").and_then(|v| v.as_u64()) {
                            uncached_in = pt;
                        }
                        if let Some(cr) = val.pointer("/message/usage/cache_read_input_tokens").and_then(|v| v.as_u64()) {
                            cache_read = cr;
                        }
                    }
                    "content_block_delta" => {
                        if val.pointer("/delta/type").and_then(|v| v.as_str()) == Some("text_delta")
                            && let Some(text) = val.pointer("/delta/text").and_then(|v| v.as_str())
                            && !text.is_empty()
                        {
                            emitted_any = true;
                            full.push_str(text);
                            on_delta(text.to_string());
                        }
                    }
                    "message_delta" => {
                        if let Some(ot) = val.pointer("/usage/output_tokens").and_then(|v| v.as_u64()) {
                            output_tokens = ot;
                        }
                    }
                    _ => {}
                }
            }
        }
        let input_tokens = uncached_in.saturating_add(cache_read);
        let (cost_usd, pricing_unknown) =
            compute_token_cost(model_spec, input_tokens, cache_read, output_tokens);
        Ok(LlmResponse {
            content: full,
            provider_id: self.provider_id.clone(),
            model: returned_model,
            latency_ms: t0.elapsed().as_millis() as u64,
            input_tokens,
            cached_input_tokens: cache_read,
            output_tokens,
            cost_usd,
            pricing_unknown,
            used_fallback: false,
        })
    }
}
