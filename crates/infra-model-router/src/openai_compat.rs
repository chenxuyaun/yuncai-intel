use crate::catalog::ModelSpec;
use crate::pricing::compute_token_cost;
use futures_util::StreamExt;
use ports::{ImageGenRequest, ImageGenResult, LlmRequest, LlmResponse, PortError};
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;

pub struct QpsLimiter {
    min_interval: Duration,
    last: Mutex<Instant>,
}

impl QpsLimiter {
    pub fn new(qps: f64) -> Self {
        let interval = Duration::from_secs_f64((1.0 / qps.max(0.5)).max(0.05));
        Self {
            min_interval: interval,
            last: Mutex::new(Instant::now() - interval),
        }
    }

    pub async fn acquire(&self) {
        let mut last = self.last.lock().await;
        let elapsed = last.elapsed();
        if elapsed < self.min_interval {
            tokio::time::sleep(self.min_interval - elapsed).await;
        }
        *last = Instant::now();
    }
}

pub struct OpenAiCompatEndpoint {
    pub provider_id: String,
    pub base_url: String,
    pub api_key: String,
    pub http: reqwest::Client,
    pub image_http: reqwest::Client,
    pub limiter: Arc<QpsLimiter>,
}

impl OpenAiCompatEndpoint {
    pub fn new(
        provider_id: String,
        base_url: String,
        api_key: String,
        qps_limit: f64,
        timeout_secs: u64,
    ) -> Result<Self, PortError> {
        let timeout = Duration::from_secs(timeout_secs.clamp(10, 300));
        let http = reqwest::Client::builder()
            .timeout(timeout)
            .connect_timeout(Duration::from_secs(15))
            .pool_idle_timeout(Duration::from_secs(15))
            .tcp_keepalive(Duration::from_secs(15))
            .build()
            .map_err(|e| PortError::Upstream(e.to_string()))?;
        // Dedicated client for slow image generation: disables idle keep-alive reuse so
        // back-to-back calls through TUN/fake-IP proxies never hang on a stale socket.
        let image_http = reqwest::Client::builder()
            .timeout(timeout)
            .connect_timeout(Duration::from_secs(15))
            .pool_max_idle_per_host(0)
            .http1_only()
            .tcp_keepalive(Duration::from_secs(15))
            .build()
            .map_err(|e| PortError::Upstream(e.to_string()))?;
        Ok(Self {
            provider_id,
            base_url: base_url.trim().trim_end_matches('/').to_string(),
            api_key: api_key.trim().to_string(),
            http,
            image_http,
            limiter: Arc::new(QpsLimiter::new(qps_limit)),
        })
    }

    fn chat_url(&self) -> String {
        if self.base_url.ends_with("/v1") {
            format!("{}/chat/completions", self.base_url)
        } else {
            format!("{}/v1/chat/completions", self.base_url)
        }
    }

    fn images_url(&self) -> String {
        if self.base_url.ends_with("/v1") {
            format!("{}/images/generations", self.base_url)
        } else {
            format!("{}/v1/images/generations", self.base_url)
        }
    }

    fn format_reqwest_err(e: &reqwest::Error) -> String {
        use std::error::Error;
        let mut msg = e.to_string();
        let mut src = e.source();
        while let Some(s) = src {
            msg.push_str(&format!(" | cause: {s}"));
            src = s.source();
        }
        msg
    }

    async fn post_with_retry(&self, url: &str, body: &Value) -> Result<reqwest::Response, PortError> {
        let mut delay = Duration::from_millis(400);
        for attempt in 0..3 {
            self.limiter.acquire().await;
            let mut req = self.http.post(url).json(body);
            if !self.api_key.is_empty() {
                req = req.bearer_auth(&self.api_key);
            }
            let resp = match req.send().await {
                Ok(r) => r,
                Err(e) => {
                    // Retry transient connection/reset errors (e.g., stale proxy pool socket) without double-billing.
                    if attempt < 2 && (e.is_connect() || e.is_body()) {
                        tokio::time::sleep(delay).await;
                        delay *= 2;
                        continue;
                    }
                    return Err(PortError::Upstream(format!(
                        "[{}] 请求失败：{}",
                        self.provider_id,
                        Self::format_reqwest_err(&e)
                    )));
                }
            };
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
                    "[{}] HTTP {status}: {short}",
                    self.provider_id
                )));
            }
            return Ok(resp);
        }
        Err(PortError::Upstream(format!("[{}] 持续返回 429 限流", self.provider_id)))
    }

    async fn post_image_fresh(&self, url: &str, body: &Value) -> Result<reqwest::Response, PortError> {
        let mut delay = Duration::from_millis(600);
        for attempt in 0..2 {
            self.limiter.acquire().await;
            let mut req = self
                .image_http
                .post(url)
                .header(reqwest::header::CONNECTION, "close")
                .json(body);
            if !self.api_key.is_empty() {
                req = req.bearer_auth(&self.api_key);
            }
            let resp = match req.send().await {
                Ok(r) => r,
                Err(e) => {
                    if attempt == 0 && (e.is_connect() || e.is_body()) {
                        tokio::time::sleep(delay).await;
                        delay *= 2;
                        continue;
                    }
                    return Err(PortError::Upstream(format!(
                        "[{}] 请求失败：{}",
                        self.provider_id,
                        Self::format_reqwest_err(&e)
                    )));
                }
            };
            let status = resp.status().as_u16();
            if matches!(status, 429 | 502 | 503 | 504) && attempt == 0 {
                tokio::time::sleep(delay).await;
                continue;
            }
            if !resp.status().is_success() {
                let txt = resp.text().await.unwrap_or_default();
                let short: String = txt.chars().take(180).collect();
                return Err(PortError::Upstream(format!(
                    "[{}] HTTP {status}: {short}",
                    self.provider_id
                )));
            }
            return Ok(resp);
        }
        Err(PortError::Upstream(format!("[{}] 生图请求重试后仍失败", self.provider_id)))
    }

    pub async fn complete(
        &self,
        model_id: &str,
        model_spec: Option<&ModelSpec>,
        req: &LlmRequest,
    ) -> Result<LlmResponse, PortError> {
        let t0 = Instant::now();
        let mut payload = json!({
            "model": model_id,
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
        let data: Value = self
            .post_with_retry(&self.chat_url(), &payload)
            .await?
            .json()
            .await
            .map_err(|e| PortError::Upstream(format!("[{}] 解析响应失败：{e}", self.provider_id)))?;

        let content = data
            .pointer("/choices/0/message/content")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string();
        let returned_model = data
            .get("model")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(model_id)
            .to_string();
        let input_tokens = data.pointer("/usage/prompt_tokens").and_then(|v| v.as_u64()).unwrap_or(0);
        let cached_input_tokens = data
            .pointer("/usage/prompt_cache_hit_tokens")
            .or_else(|| data.pointer("/usage/prompt_tokens_details/cached_tokens"))
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        let output_tokens = data.pointer("/usage/completion_tokens").and_then(|v| v.as_u64()).unwrap_or(0);
        let (cost_usd, pricing_unknown) =
            compute_token_cost(model_spec, input_tokens, cached_input_tokens, output_tokens);

        Ok(LlmResponse {
            content,
            provider_id: self.provider_id.clone(),
            model: returned_model,
            latency_ms: t0.elapsed().as_millis() as u64,
            input_tokens,
            cached_input_tokens,
            output_tokens,
            cost_usd,
            pricing_unknown,
            used_fallback: false,
        })
    }

    /// Streams SSE deltas. Returns `(Err, emitted_any)` so the router only falls back
    /// before the first token is sent to preserve article coherence.
    pub async fn complete_stream(
        &self,
        model_id: &str,
        model_spec: Option<&ModelSpec>,
        req: &LlmRequest,
        on_delta: &(dyn Fn(String) + Send + Sync),
    ) -> Result<LlmResponse, (PortError, bool)> {
        let t0 = Instant::now();
        let payload = json!({
            "model": model_id,
            "stream": true,
            "stream_options": { "include_usage": true },
            "temperature": req.temperature,
            "messages": [
                { "role": "system", "content": req.static_system_prefix },
                { "role": "user", "content": req.user_prompt },
            ]
        });
        let resp = self
            .post_with_retry(&self.chat_url(), &payload)
            .await
            .map_err(|e| (e, false))?;
        let mut stream = resp.bytes_stream();
        let mut buf: Vec<u8> = Vec::new();
        let mut full = String::new();
        let mut emitted_any = false;
        let mut returned_model = model_id.to_string();
        let (mut input_tokens, mut cached_input_tokens, mut output_tokens) = (0u64, 0u64, 0u64);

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
                if d.is_empty() || d == "[DONE]" {
                    continue;
                }
                let Ok(val) = serde_json::from_str::<Value>(d) else {
                    continue;
                };
                if let Some(m) = val.get("model").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
                    returned_model = m.to_string();
                }
                if let Some(delta) = val.pointer("/choices/0/delta/content").and_then(|v| v.as_str())
                    && !delta.is_empty()
                {
                    emitted_any = true;
                    full.push_str(delta);
                    on_delta(delta.to_string());
                }
                if let Some(u) = val.get("usage") {
                    if let Some(pt) = u.get("prompt_tokens").and_then(|v| v.as_u64()) {
                        input_tokens = pt;
                    }
                    if let Some(ct) = u
                        .get("prompt_cache_hit_tokens")
                        .or_else(|| u.pointer("/prompt_tokens_details/cached_tokens"))
                        .and_then(|v| v.as_u64())
                    {
                        cached_input_tokens = ct;
                    }
                    if let Some(ot) = u.get("completion_tokens").and_then(|v| v.as_u64()) {
                        output_tokens = ot;
                    }
                }
            }
        }
        let (cost_usd, pricing_unknown) =
            compute_token_cost(model_spec, input_tokens, cached_input_tokens, output_tokens);
        Ok(LlmResponse {
            content: full,
            provider_id: self.provider_id.clone(),
            model: returned_model,
            latency_ms: t0.elapsed().as_millis() as u64,
            input_tokens,
            cached_input_tokens,
            output_tokens,
            cost_usd,
            pricing_unknown,
            used_fallback: false,
        })
    }

    pub async fn generate_image(
        &self,
        model_id: &str,
        req: &ImageGenRequest,
    ) -> Result<ImageGenResult, PortError> {
        let t0 = Instant::now();
        let body = json!({
            "model": model_id,
            "prompt": req.prompt,
            "size": req.size,
            "n": 1,
            "response_format": "b64_json"
        });
        let resp = self.post_image_fresh(&self.images_url(), &body).await?;
        let data: Value = resp
            .json()
            .await
            .map_err(|e| PortError::Upstream(format!("[{}] 解析生图 JSON 失败：{e}", self.provider_id)))?;
        let bytes = if let Some(b64) = data.pointer("/data/0/b64_json").and_then(|v| v.as_str()) {
            decode_base64_simple(b64).map_err(|e| PortError::Upstream(format!("封面 base64 解码失败：{e}")))?
        } else if let Some(img_url) = data.pointer("/data/0/url").and_then(|v| v.as_str()) {
            let r = self
                .http
                .get(img_url)
                .timeout(Duration::from_secs(30))
                .send()
                .await
                .map_err(|e| PortError::Upstream(format!("下载封面 URL 失败：{e}")))?;
            if !r.status().is_success() {
                return Err(PortError::Upstream(format!("下载封面 URL HTTP {}", r.status())));
            }
            r.bytes()
                .await
                .map_err(|e| PortError::Upstream(e.to_string()))?
                .to_vec()
        } else {
            return Err(PortError::Upstream("生图服务未返回 b64_json 或 url".into()));
        };
        if bytes.is_empty() {
            return Err(PortError::Upstream("生图返回空字节".into()));
        }
        Ok(ImageGenResult {
            bytes,
            content_type: "image/png".into(),
            provider_id: self.provider_id.clone(),
            model: model_id.to_string(),
            latency_ms: t0.elapsed().as_millis() as u64,
            estimated_cost_usd: 0.0,
            pricing_unknown: true,
        })
    }
}

pub fn decode_base64_simple(input: &str) -> Result<Vec<u8>, String> {
    let cleaned: Vec<u8> = input
        .bytes()
        .filter(|b| !b.is_ascii_whitespace())
        .collect();
    if cleaned.is_empty() || cleaned.len() % 4 != 0 {
        return Err("invalid base64 length".into());
    }
    let val = |b: u8| -> Result<u8, String> {
        match b {
            b'A'..=b'Z' => Ok(b - b'A'),
            b'a'..=b'z' => Ok(b - b'a' + 26),
            b'0'..=b'9' => Ok(b - b'0' + 52),
            b'+' => Ok(62),
            b'/' => Ok(63),
            _ => Err("invalid base64 char".into()),
        }
    };
    let mut out = Vec::with_capacity(cleaned.len() / 4 * 3);
    for chunk in cleaned.chunks_exact(4) {
        let a = val(chunk[0])?;
        let b = val(chunk[1])?;
        out.push((a << 2) | (b >> 4));
        if chunk[2] != b'=' {
            let c = val(chunk[2])?;
            out.push((b << 4) | (c >> 2));
            if chunk[3] != b'=' {
                let d = val(chunk[3])?;
                out.push((c << 6) | d);
            }
        }
    }
    Ok(out)
}
