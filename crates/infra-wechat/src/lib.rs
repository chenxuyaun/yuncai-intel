use async_trait::async_trait;
use ports::{DraftReceipt, PortError, PublisherPort};
use regex::Regex;
use reqwest::multipart::{Form, Part};
use shared_kernel::{ApprovalAuthority, HumanApprovalToken};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use tokio::sync::Mutex;

const DEFAULT_COVER_PNG: &[u8] = include_bytes!("../assets/default_cover.png");

struct CachedToken {
    value: String,
    expires_at: Instant,
}

/// Hard-isolated WeChat Draft Box adapter.
/// - Single-flight `access_token` cache (TTL 7,000s, respects daily 2,000-call cap).
/// - Same-session `/cgi-bin/media/uploadimg` CDN transfer for external Markdown images.
/// - Automatic default 900×383 cover upload via `/cgi-bin/material/add_material?type=image` when `WECHAT_DEFAULT_THUMB_MEDIA_ID` is unset.
/// - Safe UTF-8 byte-aware truncation for title (<=64 chars) & author (<=16 bytes).
/// - Physically contains NO mass-send or `freepublish` endpoints.
pub struct WeChatDraftPublisher {
    authority: Arc<ApprovalAuthority>,
    app_id: String,
    app_secret: String,
    http: reqwest::Client,
    token_cache: Mutex<Option<CachedToken>>,
    thumb_cache: Mutex<Option<String>>,
}

impl WeChatDraftPublisher {
    pub fn from_env(authority: Arc<ApprovalAuthority>) -> Result<Self, PortError> {
        let app_id = std::env::var("WECHAT_APP_ID")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| PortError::MissingConfig("必须配置 WECHAT_APP_ID".into()))?;
        let app_secret = std::env::var("WECHAT_APP_SECRET")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| PortError::MissingConfig("必须配置 WECHAT_APP_SECRET".into()))?;
        let env_thumb = std::env::var("WECHAT_DEFAULT_THUMB_MEDIA_ID")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        Ok(Self {
            authority,
            app_id,
            app_secret,
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(20))
                .build()
                .map_err(|e| PortError::Upstream(e.to_string()))?,
            token_cache: Mutex::new(None),
            thumb_cache: Mutex::new(env_thumb),
        })
    }

    async fn ensure_default_thumb_media_id(&self, access_token: &str) -> Result<String, PortError> {
        let mut guard = self.thumb_cache.lock().await;
        if let Some(id) = guard.as_ref() {
            return Ok(id.clone());
        }
        let part = Part::bytes(DEFAULT_COVER_PNG.to_vec())
            .file_name("yuncai_default_cover.png")
            .mime_str("image/png")
            .map_err(|e| PortError::Upstream(e.to_string()))?;
        let form = Form::new().part("media", part);
        let resp: serde_json::Value = self
            .http
            .post("https://api.weixin.qq.com/cgi-bin/material/add_material")
            .query(&[("access_token", access_token), ("type", "image")])
            .multipart(form)
            .send()
            .await
            .map_err(|e| PortError::Upstream(format!("微信上传默认封面失败：{e}")))?
            .json()
            .await
            .map_err(|e| PortError::Upstream(format!("微信封面上传 JSON 解析失败：{e}")))?;
        let media_id = resp
            .get("media_id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| {
                PortError::Upstream(format!(
                    "微信默认封面未返回 media_id（errcode: {} / {}）",
                    resp.get("errcode").and_then(|v| v.as_i64()).unwrap_or(-1),
                    resp.get("errmsg").and_then(|v| v.as_str()).unwrap_or("unknown")
                ))
            })?
            .to_string();
        *guard = Some(media_id.clone());
        Ok(media_id)
    }

    async fn get_token_single_flight(&self) -> Result<String, PortError> {
        let mut guard = self.token_cache.lock().await;
        if let Some(cached) = guard.as_ref()
            && Instant::now() < cached.expires_at
        {
            return Ok(cached.value.clone());
        }
        let resp: serde_json::Value = self
            .http
            .get("https://api.weixin.qq.com/cgi-bin/token")
            .query(&[
                ("grant_type", "client_credential"),
                ("appid", self.app_id.as_str()),
                ("secret", self.app_secret.as_str()),
            ])
            .send()
            .await
            .map_err(|e| PortError::Upstream(format!("微信获取 token 失败：{e}")))?
            .json()
            .await
            .map_err(|e| PortError::Upstream(format!("微信 token JSON 解析失败：{e}")))?;

        let token = resp
            .get("access_token")
            .and_then(|v| v.as_str())
            .ok_or_else(|| {
                PortError::Upstream(format!(
                    "微信未返回 access_token（errcode: {} / {}）",
                    resp.get("errcode").and_then(|v| v.as_i64()).unwrap_or(-1),
                    resp.get("errmsg").and_then(|v| v.as_str()).unwrap_or("unknown")
                ))
            })?
            .to_string();

        *guard = Some(CachedToken {
            value: token.clone(),
            expires_at: Instant::now() + Duration::from_secs(7000),
        });
        Ok(token)
    }

    async fn transfer_image_to_cdn(&self, access_token: &str, image_url: &str) -> Result<String, PortError> {
        let bytes = self
            .http
            .get(image_url)
            .send()
            .await
            .map_err(|e| PortError::Upstream(format!("下载配图失败：{e}")))?
            .bytes()
            .await
            .map_err(|e| PortError::Upstream(e.to_string()))?;
        let part = Part::bytes(bytes.to_vec()).file_name("article_img.png").mime_str("image/png").map_err(|e| PortError::Upstream(e.to_string()))?;
        let form = Form::new().part("media", part);
        let resp: serde_json::Value = self
            .http
            .post("https://api.weixin.qq.com/cgi-bin/media/uploadimg")
            .query(&[("access_token", access_token)])
            .multipart(form)
            .send()
            .await
            .map_err(|e| PortError::Upstream(format!("微信 uploadimg 失败：{e}")))?
            .json()
            .await
            .map_err(|e| PortError::Upstream(e.to_string()))?;
        resp.get("url")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .ok_or_else(|| PortError::Upstream(format!("微信 uploadimg 未返回 URL：{resp}")))
    }

    pub fn truncate_utf8_bytes(s: &str, max_bytes: usize) -> String {
        let mut out = String::new();
        for ch in s.chars() {
            if out.len() + ch.len_utf8() > max_bytes {
                break;
            }
            out.push(ch);
        }
        out
    }

    async fn compile_inline_html(&self, access_token: &str, markdown: &str) -> Result<(String, usize), PortError> {
        static IMG_RE: OnceLock<Regex> = OnceLock::new();
        let img_re = IMG_RE.get_or_init(|| Regex::new(r"!\[([^\]]*)\]\((https?://[^)\s]+)\)").expect("img re"));

        let mut uploaded = 0usize;
        let mut html_parts = Vec::new();
        for block in markdown.split("\n\n") {
            let trimmed = block.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Some(h) = trimmed.strip_prefix("## ") {
                html_parts.push(format!("<h2 style=\"font-size:18px;font-weight:700;color:#2c1d13;margin:18px 0 8px;\">{}</h2>", h.trim()));
            } else if let Some(h) = trimmed.strip_prefix("# ") {
                html_parts.push(format!("<h1 style=\"font-size:21px;font-weight:800;color:#2c1d13;margin:16px 0 10px;\">{}</h1>", h.trim()));
            } else if let Some(cap) = img_re.captures(trimmed) {
                let alt = cap.get(1).map(|m| m.as_str()).unwrap_or("配图");
                let raw_url = cap.get(2).map(|m| m.as_str()).unwrap_or_default();
                let cdn_url = if raw_url.contains("mmbiz.qpic.cn") {
                    raw_url.to_string()
                } else {
                    let u = self.transfer_image_to_cdn(access_token, raw_url).await?;
                    uploaded += 1;
                    u
                };
                html_parts.push(format!("<p style=\"text-align:center;margin:12px 0;\"><img src=\"{cdn_url}\" alt=\"{alt}\" style=\"max-width:100%;border-radius:8px;\"/></p>"));
            } else {
                html_parts.push(format!("<p style=\"font-size:15px;line-height:1.8;color:#222;margin:10px 0;\">{}</p>", trimmed.replace('\n', "<br/>")));
            }
        }
        Ok((format!("<section>{}</section>", html_parts.join("")), uploaded))
    }
}

#[async_trait]
impl PublisherPort for WeChatDraftPublisher {
    async fn push_wechat_draft_only(
        &self,
        title: &str,
        author: &str,
        markdown: &str,
        article_sha256: &str,
        approval: &HumanApprovalToken,
    ) -> Result<DraftReceipt, PortError> {
        self.authority
            .verify_token(approval, article_sha256)
            .map_err(|e| PortError::SecurityBlocked(e.to_string()))?;

        let access_token = self.get_token_single_flight().await?;
        let thumb_media_id = self.ensure_default_thumb_media_id(&access_token).await?;
        let (html, uploaded_images) = self.compile_inline_html(&access_token, markdown).await?;
        let safe_title: String = title.chars().take(60).collect();
        let safe_author = Self::truncate_utf8_bytes(author, 16);
        let plain_digest: String = markdown
            .lines()
            .map(|l| l.trim().trim_start_matches('#').trim())
            .find(|l| !l.is_empty() && *l != safe_title)
            .unwrap_or(&safe_title)
            .chars()
            .take(54)
            .collect();

        let draft_resp: serde_json::Value = self
            .http
            .post("https://api.weixin.qq.com/cgi-bin/draft/add")
            .query(&[("access_token", access_token.as_str())])
            .json(&serde_json::json!({
                "articles": [{
                    "article_type": "news",
                    "title": safe_title,
                    "author": safe_author,
                    "digest": plain_digest,
                    "content": html,
                    "thumb_media_id": thumb_media_id,
                    "need_open_comment": 0,
                    "only_fans_can_comment": 0
                }]
            }))
            .send()
            .await
            .map_err(|e| PortError::Upstream(format!("微信 draft/add 失败：{e}")))?
            .json()
            .await
            .map_err(|e| PortError::Upstream(format!("微信 draft/add JSON 解析失败：{e}")))?;

        let media_id = draft_resp
            .get("media_id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| {
                PortError::Upstream(format!(
                    "微信 draft/add 报错（errcode: {} / {}）",
                    draft_resp.get("errcode").and_then(|v| v.as_i64()).unwrap_or(-1),
                    draft_resp.get("errmsg").and_then(|v| v.as_str()).unwrap_or("unknown")
                ))
            })?;

        Ok(DraftReceipt {
            channel: "wechat_draft_only".into(),
            media_id: media_id.to_string(),
            mode: "live_wechat_draft_add".into(),
            uploaded_images,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncates_author_safely_within_16_utf8_bytes() {
        let s = WeChatDraftPublisher::truncate_utf8_bytes("云说专栏主笔组", 16);
        assert!(s.len() <= 16);
        assert!(std::str::from_utf8(s.as_bytes()).is_ok());
    }
}
