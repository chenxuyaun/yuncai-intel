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

    pub fn detect_image_meta(bytes: &[u8]) -> (&'static str, &'static str) {
        if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
            ("image/jpeg", "jpg")
        } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
            ("image/webp", "webp")
        } else {
            ("image/png", "png")
        }
    }

    /// WeChat `material/add_material?type=image` rejects WebP (`errcode: 40113`).
    /// Converts WebP (or any non-PNG/JPEG cover) to lossless PNG in pure Rust before uploading.
    pub fn ensure_wechat_supported_image(bytes: &[u8]) -> Result<(Vec<u8>, &'static str, &'static str), PortError> {
        let (mime, ext) = Self::detect_image_meta(bytes);
        if mime == "image/png" || mime == "image/jpeg" {
            return Ok((bytes.to_vec(), mime, ext));
        }
        let dyn_img = image::load_from_memory(bytes)
            .map_err(|e| PortError::Upstream(format!("解析封面图像（{mime}）失败：{e}")))?;
        let mut png_out = std::io::Cursor::new(Vec::new());
        dyn_img
            .write_to(&mut png_out, image::ImageFormat::Png)
            .map_err(|e| PortError::Upstream(format!("转码封面为 PNG 失败：{e}")))?;
        let converted = png_out.into_inner();
        // If lossless PNG exceeds WeChat's 10MB image cap, fall back to RGB JPEG.
        if converted.len() > 9 * 1024 * 1024 {
            let mut jpg_out = std::io::Cursor::new(Vec::new());
            dyn_img
                .to_rgb8()
                .write_to(&mut jpg_out, image::ImageFormat::Jpeg)
                .map_err(|e| PortError::Upstream(format!("转码封面为 JPEG 失败：{e}")))?;
            return Ok((jpg_out.into_inner(), "image/jpeg", "jpg"));
        }
        Ok((converted, "image/png", "png"))
    }

    async fn upload_thumb_bytes(&self, access_token: &str, bytes: &[u8], base_name: &str) -> Result<String, PortError> {
        let (upload_bytes, mime, ext) = Self::ensure_wechat_supported_image(bytes)?;
        let part = Part::bytes(upload_bytes)
            .file_name(format!("{base_name}.{ext}"))
            .mime_str(mime)
            .map_err(|e| PortError::Upstream(e.to_string()))?;
        let form = Form::new().part("media", part);
        let resp: serde_json::Value = self
            .http
            .post("https://api.weixin.qq.com/cgi-bin/material/add_material")
            .query(&[("access_token", access_token), ("type", "image")])
            .multipart(form)
            .send()
            .await
            .map_err(|e| PortError::Upstream(format!("微信上传封面失败：{e}")))?
            .json()
            .await
            .map_err(|e| PortError::Upstream(format!("微信封面上传 JSON 解析失败：{e}")))?;
        resp.get("media_id")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .ok_or_else(|| {
                PortError::Upstream(format!(
                    "微信封面未返回 media_id（errcode: {} / {}）",
                    resp.get("errcode").and_then(|v| v.as_i64()).unwrap_or(-1),
                    resp.get("errmsg").and_then(|v| v.as_str()).unwrap_or("unknown")
                ))
            })
    }

    async fn ensure_default_thumb_media_id(&self, access_token: &str) -> Result<String, PortError> {
        let mut guard = self.thumb_cache.lock().await;
        if let Some(id) = guard.as_ref() {
            return Ok(id.clone());
        }
        let media_id = self
            .upload_thumb_bytes(access_token, DEFAULT_COVER_PNG, "yuncai_default_cover")
            .await?;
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
        let (upload_bytes, mime, ext) = Self::ensure_wechat_supported_image(&bytes)?;
        let part = Part::bytes(upload_bytes)
            .file_name(format!("article_img.{ext}"))
            .mime_str(mime)
            .map_err(|e| PortError::Upstream(e.to_string()))?;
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

    fn escape_html(s: &str) -> String {
        s.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    }

    fn format_inline(s: &str) -> String {
        static BOLD_RE: OnceLock<Regex> = OnceLock::new();
        static CODE_RE: OnceLock<Regex> = OnceLock::new();
        let bold_re = BOLD_RE.get_or_init(|| Regex::new(r"\*\*([^*]+)\*\*").expect("bold re"));
        let code_re = CODE_RE.get_or_init(|| Regex::new(r"`([^`]+)`").expect("code re"));

        let escaped = Self::escape_html(s);
        let with_bold = bold_re.replace_all(&escaped, "<strong style=\"color:#111827;font-weight:700;\">$1</strong>");
        code_re
            .replace_all(
                &with_bold,
                "<code style=\"background:#f1f5f9;color:#0f172a;padding:1px 4px;border-radius:4px;font-size:13px;\">$1</code>",
            )
            .into_owned()
    }

    fn render_table(lines: &[&str]) -> String {
        if lines.len() < 2 {
            return String::new();
        }
        let parse_row = |line: &str| -> Vec<String> {
            line.trim()
                .trim_matches('|')
                .split('|')
                .map(|c| Self::format_inline(c.trim()))
                .collect()
        };
        let headers = parse_row(lines[0]);
        let body_start = if lines.len() >= 2 && lines[1].contains("---") { 2 } else { 1 };
        let th_html: String = headers
            .iter()
            .map(|h| format!("<th style=\"padding:7px 9px;border:1px solid #e2e8f0;background:#f8fafc;text-align:left;font-size:13px;color:#0f172a;font-weight:700;\">{h}</th>"))
            .collect();
        let mut rows_html = String::new();
        for row_line in &lines[body_start..] {
            if row_line.trim().is_empty() {
                continue;
            }
            let cells = parse_row(row_line);
            let td_html: String = cells
                .iter()
                .map(|c| format!("<td style=\"padding:7px 9px;border:1px solid #e2e8f0;font-size:13px;color:#334155;line-height:1.5;\">{c}</td>"))
                .collect();
            rows_html.push_str(&format!("<tr>{td_html}</tr>"));
        }
        format!(
            "<table style=\"width:100%;border-collapse:collapse;margin:14px 0;\"><thead><tr>{th_html}</tr></thead><tbody>{rows_html}</tbody></table>"
        )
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
            let lines: Vec<&str> = trimmed.lines().collect();
            if let Some(h) = trimmed.strip_prefix("### ") {
                html_parts.push(format!("<h3 style=\"font-size:16px;font-weight:700;color:#1e293b;margin:14px 0 6px;\">{}</h3>", Self::format_inline(h.trim())));
            } else if let Some(h) = trimmed.strip_prefix("## ") {
                html_parts.push(format!("<h2 style=\"font-size:18px;font-weight:700;color:#111827;margin:20px 0 8px;padding-bottom:4px;border-bottom:1px solid #e2e8f0;\">{}</h2>", Self::format_inline(h.trim())));
            } else if let Some(h) = trimmed.strip_prefix("# ") {
                html_parts.push(format!("<h1 style=\"font-size:21px;font-weight:800;color:#111827;margin:16px 0 10px;\">{}</h1>", Self::format_inline(h.trim())));
            } else if lines.len() >= 2 && lines[0].trim_start().starts_with('|') && lines[1].contains("---") {
                html_parts.push(Self::render_table(&lines));
            } else if lines.iter().all(|l| l.trim_start().starts_with("> ")) {
                let inner = lines
                    .iter()
                    .map(|l| Self::format_inline(l.trim_start().trim_start_matches("> ")))
                    .collect::<Vec<_>>()
                    .join("<br/>");
                html_parts.push(format!("<blockquote style=\"margin:14px 0;padding:10px 14px;border-left:3px solid #0d9488;background:#f8fafc;color:#334155;font-size:14px;line-height:1.7;\">{inner}</blockquote>"));
            } else if lines.iter().all(|l| {
                let t = l.trim_start();
                t.starts_with("- ") || t.starts_with("* ")
            }) {
                let items: String = lines
                    .iter()
                    .map(|l| {
                        let t = l.trim_start();
                        let content = t.strip_prefix("- ").or_else(|| t.strip_prefix("* ")).unwrap_or(t);
                        format!("<li style=\"margin:4px 0;font-size:15px;line-height:1.75;color:#222;\">{}</li>", Self::format_inline(content))
                    })
                    .collect();
                html_parts.push(format!("<ul style=\"margin:10px 0;padding-left:20px;\">{items}</ul>"));
            } else if let Some(cap) = img_re.captures(trimmed) {
                let alt = Self::escape_html(cap.get(1).map(|m| m.as_str()).unwrap_or("配图"));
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
                html_parts.push(format!("<p style=\"font-size:15px;line-height:1.85;color:#222;margin:10px 0;\">{}</p>", Self::format_inline(trimmed).replace('\n', "<br/>")));
            }
        }
        Ok((format!("<section style=\"font-family:-apple-system,PingFang SC,Microsoft YaHei,sans-serif;\">{}</section>", html_parts.join("")), uploaded))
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
        self.push_wechat_draft_with_cover(title, author, markdown, article_sha256, approval, None)
            .await
    }

    async fn push_wechat_draft_with_cover(
        &self,
        title: &str,
        author: &str,
        markdown: &str,
        article_sha256: &str,
        approval: &HumanApprovalToken,
        cover_bytes: Option<&[u8]>,
    ) -> Result<DraftReceipt, PortError> {
        self.authority
            .verify_token(approval, article_sha256)
            .map_err(|e| PortError::SecurityBlocked(e.to_string()))?;

        let access_token = self.get_token_single_flight().await?;
        let (thumb_media_id, cover_source) = match cover_bytes.filter(|b| !b.is_empty()) {
            Some(bytes) => {
                let id = self
                    .upload_thumb_bytes(&access_token, bytes, "yuncai_custom_cover")
                    .await?;
                (id, "custom_seaweedfs")
            }
            None => {
                let id = self.ensure_default_thumb_media_id(&access_token).await?;
                (id, "default_geometric")
            }
        };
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
            cover_source: Some(cover_source.into()),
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

    #[test]
    fn renders_markdown_table_and_inline_styles() {
        let tbl = WeChatDraftPublisher::render_table(&[
            "| 维度 | 方案 |",
            "|---|---|",
            "| **存储** | `SeaweedFS` |",
        ]);
        assert!(tbl.contains("<table"));
        assert!(tbl.contains("<strong"));
        assert!(tbl.contains("<code"));
    }

    #[test]
    fn detects_cover_image_mime_from_magic_bytes() {
        assert_eq!(WeChatDraftPublisher::detect_image_meta(&[0xFF, 0xD8, 0xFF, 0xE0]), ("image/jpeg", "jpg"));
        assert_eq!(WeChatDraftPublisher::detect_image_meta(b"RIFF\x00\x00\x00\x00WEBP"), ("image/webp", "webp"));
        assert_eq!(WeChatDraftPublisher::detect_image_meta(&[0x89, 0x50, 0x4E, 0x47]), ("image/png", "png"));
    }

    #[test]
    fn transcodes_webp_to_png_for_wechat_upload() {
        // Minimal 1x1 WebP image generated dynamically with `image` crate
        let img = image::RgbaImage::from_pixel(2, 2, image::Rgba([37, 99, 235, 255]));
        let mut webp_buf = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut webp_buf, image::ImageFormat::WebP)
            .expect("encode webp");
        let webp = webp_buf.into_inner();
        assert_eq!(WeChatDraftPublisher::detect_image_meta(&webp), ("image/webp", "webp"));
        let (out, mime, ext) = WeChatDraftPublisher::ensure_wechat_supported_image(&webp).expect("transcode");
        assert_eq!((mime, ext), ("image/png", "png"));
        assert!(out.starts_with(&[0x89, 0x50, 0x4E, 0x47]));
    }
}
