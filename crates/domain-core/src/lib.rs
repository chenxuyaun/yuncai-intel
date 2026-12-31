use chrono::{DateTime, Utc};
use regex::Regex;
use serde::{Deserialize, Serialize};
use shared_kernel::{sha256_hex, BudgetPolicy, BudgetUsage};
use std::collections::HashSet;
use std::sync::OnceLock;
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, ToSchema)]
#[repr(u8)]
pub enum SourceAuthorityTier {
    Tier1Official = 1,
    Tier2Mainstream = 2,
    Tier3Vertical = 3,
    Tier4Community = 4,
}

impl SourceAuthorityTier {
    pub fn classify_url(raw_url: &str) -> Self {
        let host = url::Url::parse(raw_url)
            .ok()
            .and_then(|u| u.host_str().map(|h| h.to_lowercase()))
            .unwrap_or_default();
        if host.ends_with(".gov.cn")
            || host.ends_with(".edu.cn")
            || host.ends_with(".gov")
            || host.ends_with(".edu")
            || host == "arxiv.org"
            || host.ends_with(".arxiv.org")
            || host == "zenodo.org"
            || host.ends_with(".zenodo.org")
            || host == "doi.org"
            || host.ends_with(".w3.org")
            || host.ends_with(".ietf.org")
            || host == "w3.org"
            || host == "ietf.org"
            || host == "github.com"
            || host == "crates.io"
            || host.ends_with("rust-lang.org")
            || host == "docs.rs"
            || host.ends_with("postgresql.org")
            || host.ends_with("nats.io")
            || host == "nature.com"
            || host == "ieee.org"
            || host == "acm.org"
            || host.starts_with("docs.")
            || host.starts_with("api-docs.")
        {
            return Self::Tier1Official;
        }
        if host.ends_with("xinhuanet.com")
            || host.ends_with("people.com.cn")
            || host.ends_with("cctv.com")
            || host.ends_with("caict.ac.cn")
            || host.ends_with("36kr.com")
            || host.ends_with("infoq.cn")
            || host.ends_with("infoq.com")
            || host.ends_with("reuters.com")
            || host.ends_with("bloomberg.com")
            || host.ends_with("techcrunch.com")
            || host.ends_with("arstechnica.com")
            || host.ends_with("theverge.com")
            || host.ends_with("wired.com")
        {
            return Self::Tier2Mainstream;
        }
        if host.contains("bbs.")
            || host.contains("forum")
            || host.contains("tieba")
            || host.contains("reddit.com")
            || host.contains("v2ex.com")
        {
            return Self::Tier4Community;
        }
        Self::Tier3Vertical
    }

    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Tier1Official,
            2 => Self::Tier2Mainstream,
            4 => Self::Tier4Community,
            _ => Self::Tier3Vertical,
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::Tier1Official => "T1 官方/论文",
            Self::Tier2Mainstream => "T2 主流权威",
            Self::Tier3Vertical => "T3 垂直机构",
            Self::Tier4Community => "T4 社区舆情",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct Topic {
    pub id: Uuid,
    pub tenant_id: Uuid,
    pub title: String,
    pub query: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct SearchHit {
    pub url: String,
    pub title: String,
    pub snippet: String,
    pub content: Option<String>,
    pub site_name: Option<String>,
    pub published_at: Option<String>,
    pub score: Option<f64>,
    pub provider: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct RawSnapshot {
    pub id: Uuid,
    pub tenant_id: Uuid,
    pub canonical_url: String,
    pub content_sha256: String,
    pub s3_bronze_uri: String,
    pub source_provider: String,
    pub authority_tier: SourceAuthorityTier,
    pub published_at: Option<DateTime<Utc>>,
    pub fetched_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CleanedDocument {
    pub id: Uuid,
    pub tenant_id: Uuid,
    pub topic_id: Uuid,
    pub snapshot_id: Uuid,
    pub title: String,
    pub canonical_url: String,
    pub site_name: String,
    pub authority_tier: SourceAuthorityTier,
    pub simhash64: u64,
    pub noise_ratio: f32,
    pub is_duplicate: bool,
    pub clean_text: String,
    pub language: String,
    pub published_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct DocumentChunk {
    pub id: Uuid,
    pub tenant_id: Uuid,
    pub document_id: Uuid,
    pub chunk_index: i32,
    pub byte_start: i32,
    pub byte_end: i32,
    pub text: String,
    pub text_sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CitationAnchor {
    pub snapshot_id: Uuid,
    pub document_id: Uuid,
    pub chunk_id: Uuid,
    pub char_start: i32,
    pub char_end: i32,
    pub verbatim_quote: String,
    pub quote_verified: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct StructuredEntity {
    pub id: Uuid,
    pub tenant_id: Uuid,
    pub topic_id: Uuid,
    pub canonical_name: String,
    pub entity_type: String,
    pub region_code: Option<String>,
    pub mention_count: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct StructuredMetric {
    pub id: Uuid,
    pub tenant_id: Uuid,
    pub topic_id: Uuid,
    pub entity_name: String,
    pub metric_key: String,
    pub raw_value_text: String,
    pub normalized_value: f64,
    pub unit_canonical: String,
    pub reporting_period: String,
    pub authority_tier: SourceAuthorityTier,
    pub citation: CitationAnchor,
    pub extractor_version: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct StructuredClaim {
    pub id: Uuid,
    pub tenant_id: Uuid,
    pub topic_id: Uuid,
    pub subject_entity: String,
    pub statement: String,
    pub stance: String,
    pub confidence: f32,
    pub verification_state: String,
    pub citation: CitationAnchor,
    pub extractor_version: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct EntityRelation {
    pub id: Uuid,
    pub tenant_id: Uuid,
    pub topic_id: Uuid,
    pub source_entity: String,
    pub target_entity: String,
    pub relation_type: String,
    pub confidence: f32,
    pub verbatim_quote: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ContradictionRecord {
    pub id: Uuid,
    pub tenant_id: Uuid,
    pub topic_id: Uuid,
    pub entity_name: String,
    pub metric_key: String,
    pub reporting_period: String,
    pub value_a: String,
    pub value_b: String,
    pub reason: String,
    pub detected_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct NumberedEvidence {
    pub ref_code: String,
    pub claim_id: Uuid,
    pub source_title: String,
    pub canonical_url: String,
    pub authority_tier: SourceAuthorityTier,
    pub verbatim_quote: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct FrozenEvidenceBundle {
    pub id: Uuid,
    pub run_id: Uuid,
    pub frozen_at: DateTime<Utc>,
    pub bundle_sha256: String,
    pub items: Vec<NumberedEvidence>,
}

impl FrozenEvidenceBundle {
    pub fn freeze(run_id: Uuid, items: Vec<NumberedEvidence>) -> Self {
        let payload = serde_json::to_vec(&items).unwrap_or_default();
        Self {
            id: Uuid::now_v7(),
            run_id,
            frozen_at: Utc::now(),
            bundle_sha256: sha256_hex(&payload),
            items,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ArticleDraft {
    pub id: Uuid,
    pub run_id: Uuid,
    pub topic_id: Uuid,
    pub title: String,
    pub markdown: String,
    pub article_sha256: String,
    pub valid_citations: Vec<String>,
    pub invalid_citations: Vec<String>,
    pub citation_coverage: f32,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct AgentCheckpoint {
    pub id: Uuid,
    pub tenant_id: Uuid,
    pub run_id: Uuid,
    pub branch_id: Uuid,
    pub parent_checkpoint_id: Option<Uuid>,
    pub node_name: String,
    pub idempotency_key: String,
    pub status: String,
    pub summary: String,
    pub input_tokens: i64,
    pub cached_input_tokens: i64,
    pub output_tokens: i64,
    pub cost_usd: f64,
    pub latency_ms: i64,
    pub created_at: DateTime<Utc>,
}

pub const WORKFLOW_KIND_INTEL_ARTICLE: &str = "intel_article";
pub const WORKFLOW_KIND_IMAGE_BATCH: &str = "image_batch";
pub const WORKFLOW_KIND_XHS_CARD: &str = "xhs_card";

pub fn default_workflow_kind() -> String {
    WORKFLOW_KIND_INTEL_ARTICLE.into()
}

pub fn parse_workflow_kind(raw: &str) -> Result<&'static str, String> {
    match raw.trim() {
        "" | WORKFLOW_KIND_INTEL_ARTICLE => Ok(WORKFLOW_KIND_INTEL_ARTICLE),
        WORKFLOW_KIND_IMAGE_BATCH => Ok(WORKFLOW_KIND_IMAGE_BATCH),
        WORKFLOW_KIND_XHS_CARD => Ok(WORKFLOW_KIND_XHS_CARD),
        other => Err(format!("未知工作流类型：{other}（目前支持 intel_article、image_batch、xhs_card）")),
    }
}

/// Pure input contract for the `image_batch` studio workflow.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ImageBatchInput {
    pub prompt: String,
    #[serde(default = "default_image_count")]
    pub count: u32,
    #[serde(default = "default_image_size")]
    pub size: String,
    #[serde(default)]
    pub style_hint: Option<String>,
    #[serde(default = "default_expand_prompt")]
    pub expand_prompt: bool,
}

fn default_image_count() -> u32 {
    1
}

fn default_image_size() -> String {
    "1024x576".into()
}

fn default_expand_prompt() -> bool {
    true
}

impl ImageBatchInput {
    pub fn normalized(self) -> Self {
        self.normalized_with_max(4)
    }

    pub fn normalized_with_max(mut self, max_batch: u32) -> Self {
        self.prompt = self.prompt.trim().to_string();
        let cap = max_batch.clamp(1, 8);
        self.count = self.count.clamp(1, cap);
        let s = self.size.trim().to_ascii_lowercase();
        let valid_wxh = s.split_once('x').is_some_and(|(w, h)| {
            matches!((w.parse::<u32>(), h.parse::<u32>()), (Ok(wv), Ok(hv)) if (256..=2048).contains(&wv) && (256..=2048).contains(&hv))
        });
        self.size = if valid_wxh { s } else { default_image_size() };
        self.style_hint = self
            .style_hint
            .map(|x| x.trim().to_string())
            .filter(|x| !x.is_empty());
        self
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct WorkflowRun {
    pub id: Uuid,
    pub tenant_id: Uuid,
    pub topic_id: Uuid,
    #[serde(default = "default_workflow_kind")]
    pub workflow_kind: String,
    pub objective: String,
    pub status: String,
    pub budget: BudgetPolicy,
    pub usage: BudgetUsage,
    pub evidence_bundle: Option<FrozenEvidenceBundle>,
    pub article: Option<ArticleDraft>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_json: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact_json: Option<serde_json::Value>,
    pub error: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OutboxEvent {
    pub id: Uuid,
    pub tenant_id: Uuid,
    pub subject: String,
    pub payload_json: serde_json::Value,
    pub attempts: i32,
}

// ---------- Pure deterministic domain logic ----------

pub fn canonicalize_url(raw: &str) -> String {
    let Ok(mut u) = url::Url::parse(raw.trim()) else {
        return raw.trim().trim_end_matches('/').to_string();
    };
    u.set_fragment(None);
    let drop_keys = ["spm", "fbclid", "gclid", "ref", "source", "from"];
    let kept: Vec<(String, String)> = u
        .query_pairs()
        .filter(|(k, _)| {
            let kl = k.to_lowercase();
            !kl.starts_with("utm_") && !drop_keys.contains(&kl.as_str())
        })
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    if kept.is_empty() {
        u.set_query(None);
    } else {
        let mut pairs = u.query_pairs_mut();
        pairs.clear();
        for (k, v) in kept {
            pairs.append_pair(&k, &v);
        }
    }
    let out = u.to_string();
    if u.path() != "/" {
        out.trim_end_matches('/').to_string()
    } else {
        out
    }
}

pub fn compute_simhash64(text: &str) -> u64 {
    let mut weights = [0i32; 64];
    let chars: Vec<char> = text
        .chars()
        .filter(|c| !c.is_whitespace() && !c.is_ascii_punctuation())
        .collect();
    if chars.is_empty() {
        return 0;
    }
    let window = if chars.len() >= 2 { 2 } else { 1 };
    for i in 0..=chars.len().saturating_sub(window) {
        let mut h: u64 = 0xcbf29ce484222325;
        for c in &chars[i..i + window] {
            for b in c.to_string().as_bytes() {
                h ^= u64::from(*b);
                h = h.wrapping_mul(0x100000001b3);
            }
        }
        for (bit, weight) in weights.iter_mut().enumerate() {
            if (h >> bit) & 1 == 1 {
                *weight += 1;
            } else {
                *weight -= 1;
            }
        }
    }
    let mut out = 0u64;
    for (bit, w) in weights.iter().enumerate() {
        if *w > 0 {
            out |= 1u64 << bit;
        }
    }
    out
}

pub fn is_near_duplicate(clean_text: &str, simhash: u64, existing: &[u64]) -> bool {
    if clean_text.chars().count() < 120 {
        return false;
    }
    existing.iter().any(|&old| (old ^ simhash).count_ones() <= 6)
}

pub fn verify_verbatim_quote(chunk_text: &str, verbatim_quote: &str) -> Option<(i32, i32)> {
    let q = verbatim_quote.trim();
    if q.chars().count() < 4 {
        return None;
    }
    if let Some(byte_idx) = chunk_text.find(q) {
        let char_start = chunk_text[..byte_idx].chars().count() as i32;
        return Some((char_start, char_start + q.chars().count() as i32));
    }
    let norm_chunk = chunk_text.split_whitespace().collect::<Vec<_>>().join(" ");
    let norm_quote = q.split_whitespace().collect::<Vec<_>>().join(" ");
    if norm_quote.chars().count() >= 6
        && let Some(byte_idx) = norm_chunk.find(&norm_quote)
    {
        let char_start = norm_chunk[..byte_idx].chars().count() as i32;
        return Some((char_start, char_start + norm_quote.chars().count() as i32));
    }
    None
}

pub fn detect_metric_contradictions(
    tenant_id: Uuid,
    topic_id: Uuid,
    metrics: &[StructuredMetric],
) -> Vec<ContradictionRecord> {
    let mut out = Vec::new();
    for i in 0..metrics.len() {
        for j in (i + 1)..metrics.len() {
            let a = &metrics[i];
            let b = &metrics[j];
            if a.entity_name.trim().to_lowercase() != b.entity_name.trim().to_lowercase()
                || a.metric_key != b.metric_key
                || a.reporting_period != b.reporting_period
                || a.unit_canonical != b.unit_canonical
            {
                continue;
            }
            let base = a.normalized_value.abs().max(b.normalized_value.abs());
            if base < f64::EPSILON {
                continue;
            }
            let ratio = (a.normalized_value - b.normalized_value).abs() / base;
            if ratio > 0.15 {
                out.push(ContradictionRecord {
                    id: Uuid::now_v7(),
                    tenant_id,
                    topic_id,
                    entity_name: a.entity_name.clone(),
                    metric_key: a.metric_key.clone(),
                    reporting_period: a.reporting_period.clone(),
                    value_a: a.raw_value_text.clone(),
                    value_b: b.raw_value_text.clone(),
                    reason: format!(
                        "同实体同周期指标偏差 {:.1}%（{} vs {}）",
                        ratio * 100.0,
                        a.raw_value_text,
                        b.raw_value_text
                    ),
                    detected_at: Utc::now(),
                });
            }
        }
    }
    out
}

pub struct CitationAudit {
    pub valid_refs: Vec<String>,
    pub invalid_refs: Vec<String>,
    pub coverage: f32,
}

pub fn audit_article_citations(markdown: &str, bundle: &FrozenEvidenceBundle) -> CitationAudit {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"\[(E\d+)\]").expect("valid cite regex"));
    let allowed: HashSet<&str> = bundle.items.iter().map(|i| i.ref_code.as_str()).collect();
    let mut valid = HashSet::new();
    let mut invalid = HashSet::new();
    for cap in re.captures_iter(markdown) {
        let code = cap.get(1).map(|m| m.as_str()).unwrap_or_default();
        if allowed.contains(code) {
            valid.insert(code.to_string());
        } else {
            invalid.insert(code.to_string());
        }
    }
    let mut valid_refs: Vec<String> = valid.into_iter().collect();
    valid_refs.sort();
    let mut invalid_refs: Vec<String> = invalid.into_iter().collect();
    invalid_refs.sort();
    let total = valid_refs.len() + invalid_refs.len();
    let coverage = if total == 0 {
        if allowed.is_empty() { 1.0 } else { 0.0 }
    } else {
        valid_refs.len() as f32 / total as f32
    };
    CitationAudit {
        valid_refs,
        invalid_refs,
        coverage,
    }
}

pub struct CleanedHtml {
    pub title: Option<String>,
    pub clean_text: String,
    pub noise_ratio: f32,
}

pub fn clean_raw_text(raw: &str) -> CleanedHtml {
    static SCRIPT_RE: OnceLock<Regex> = OnceLock::new();
    static STYLE_RE: OnceLock<Regex> = OnceLock::new();
    static NAV_RE: OnceLock<Regex> = OnceLock::new();
    static TITLE_RE: OnceLock<Regex> = OnceLock::new();
    static TAG_RE: OnceLock<Regex> = OnceLock::new();
    static JUNK_RE: OnceLock<Regex> = OnceLock::new();
    static WS_RE: OnceLock<Regex> = OnceLock::new();

    let script_re = SCRIPT_RE.get_or_init(|| Regex::new(r"(?is)<script[^>]*>.*?</script>").expect("script re"));
    let style_re = STYLE_RE.get_or_init(|| Regex::new(r"(?is)<style[^>]*>.*?</style>").expect("style re"));
    let nav_re = NAV_RE.get_or_init(|| Regex::new(r"(?is)<(nav|footer|aside|noscript)[^>]*>.*?</(nav|footer|aside|noscript)>").expect("nav re"));
    let title_re = TITLE_RE.get_or_init(|| Regex::new(r"(?is)<title[^>]*>(.*?)</title>").expect("title re"));
    let tag_re = TAG_RE.get_or_init(|| Regex::new(r"(?s)<[^>]+>").expect("tag re"));
    let junk_re = JUNK_RE.get_or_init(|| Regex::new(r"(所有外发电子邮件已被管理员全局禁用[。！.!]?|任何类型的电子邮件通知都不会发出[。！.!]?|打开\s*APP\s*APP\s*内打开|打开\s*APP[^\s。]{0,12}|u\d{6,}\s*于\s*\d+\s*小时前\s*发布(\s*第\s*\d+\s*天)?)").expect("junk re"));
    let ws_re = WS_RE.get_or_init(|| Regex::new(r"\s+").expect("ws re"));

    let raw_len = raw.chars().count().max(1);
    let title = title_re
        .captures(raw)
        .and_then(|c| c.get(1))
        .map(|m| ws_re.replace_all(m.as_str(), " ").trim().to_string())
        .filter(|s| !s.is_empty());

    let s = script_re.replace_all(raw, " ");
    let s = style_re.replace_all(&s, " ");
    let s = nav_re.replace_all(&s, " ");
    let s = tag_re.replace_all(&s, " ");
    let s = junk_re.replace_all(&s, " ");
    let s = s
        .replace("&nbsp;", " ")
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"");
    let clean_text = ws_re.replace_all(&s, " ").trim().to_string();
    let noise_ratio = (1.0 - (clean_text.chars().count() as f32 / raw_len as f32)).clamp(0.0, 0.99);
    CleanedHtml {
        title,
        clean_text,
        noise_ratio,
    }
}

pub fn chunk_text_utf8(tenant_id: Uuid, document_id: Uuid, text: &str, max_chars: usize) -> Vec<DocumentChunk> {
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    if chars.is_empty() {
        return Vec::new();
    }
    let step = max_chars.max(200);
    let overlap = (step / 6).min(120);
    let mut chunks = Vec::new();
    let mut start_idx = 0usize;
    let mut chunk_index = 0i32;
    while start_idx < chars.len() {
        let end_idx = (start_idx + step).min(chars.len());
        let byte_start = chars[start_idx].0;
        let byte_end = if end_idx < chars.len() { chars[end_idx].0 } else { text.len() };
        let slice = text[byte_start..byte_end].trim();
        if !slice.is_empty() {
            chunks.push(DocumentChunk {
                id: Uuid::now_v7(),
                tenant_id,
                document_id,
                chunk_index,
                byte_start: byte_start as i32,
                byte_end: byte_end as i32,
                text: slice.to_string(),
                text_sha256: sha256_hex(slice.as_bytes()),
            });
            chunk_index += 1;
        }
        if end_idx >= chars.len() {
            break;
        }
        start_idx = end_idx.saturating_sub(overlap);
    }
    chunks
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_workflow_kind_and_normalizes_image_batch_input() {
        assert_eq!(parse_workflow_kind("").unwrap(), WORKFLOW_KIND_INTEL_ARTICLE);
        assert_eq!(parse_workflow_kind("intel_article").unwrap(), WORKFLOW_KIND_INTEL_ARTICLE);
        assert_eq!(parse_workflow_kind("image_batch").unwrap(), WORKFLOW_KIND_IMAGE_BATCH);
        assert_eq!(parse_workflow_kind("xhs_card").unwrap(), WORKFLOW_KIND_XHS_CARD);
        assert!(parse_workflow_kind("unknown_flow").is_err());

        let normalized = ImageBatchInput {
            prompt: "  赛博风格咖啡馆  ".into(),
            count: 99,
            size: "invalid".into(),
            style_hint: Some("   ".into()),
            expand_prompt: true,
        }
        .normalized();
        assert_eq!(normalized.prompt, "赛博风格咖啡馆");
        assert_eq!(normalized.count, 4);
        assert_eq!(normalized.size, "1024x576");
        assert_eq!(normalized.style_hint, None);

        let custom = ImageBatchInput {
            prompt: "test".into(),
            count: 6,
            size: "1200x630".into(),
            style_hint: None,
            expand_prompt: false,
        }
        .normalized_with_max(8);
        assert_eq!(custom.count, 6);
        assert_eq!(custom.size, "1200x630");
    }

    #[test]
    fn short_snippets_are_not_falsely_deduplicated_by_simhash() {
        let s1 = "DeepSeek 推理成本优化分析";
        let s2 = "DeepSeek 推理成本优化实践";
        let h1 = compute_simhash64(s1);
        let h2 = compute_simhash64(s2);
        assert!(!is_near_duplicate(s2, h2, &[h1]));
    }

    #[test]
    fn verbatim_verification_and_citation_audit_work() {
        let text = "实测显示 HBM 需求降至原来的 1/4，SSD 需求降至 1/8。";
        assert!(verify_verbatim_quote(text, "HBM 需求降至原来的 1/4").is_some());
        assert!(verify_verbatim_quote(text, "HBM 需求降至原来的 1/10").is_none());
        let b = FrozenEvidenceBundle::freeze(
            Uuid::now_v7(),
            vec![NumberedEvidence {
                ref_code: "E1".into(),
                claim_id: Uuid::now_v7(),
                source_title: "t".into(),
                canonical_url: "https://example.org".into(),
                authority_tier: SourceAuthorityTier::Tier1Official,
                verbatim_quote: "HBM".into(),
            }],
        );
        let a = audit_article_citations("[E1] [E2]", &b);
        assert_eq!(a.valid_refs, vec!["E1"]);
        assert_eq!(a.invalid_refs, vec!["E2"]);
    }

    #[test]
    fn parses_verify_report_with_and_without_markdown_fences() {
        let fenced = "```json\n{\"verdict\":\"revise\",\"issues\":[{\"type\":\"ai_tone\",\"excerpt\":\"值得注意的是\",\"reason\":\"改为直接陈述\"}],\"summary\":\"1处AI腔\"}\n```";
        let r = parse_verify_report(fenced).expect("parse fenced json");
        assert_eq!(r.verdict, "revise");
        assert_eq!(r.issues.len(), 1);
        assert_eq!(r.issues[0].issue_type, "ai_tone");

        let plain = r#"{"verdict":"pass","issues":[],"summary":"事实有据，行文克制"}"#;
        let r2 = parse_verify_report(plain).expect("parse plain json");
        assert_eq!(r2.verdict, "pass");
        assert!(r2.issues.is_empty());

        assert!(parse_verify_report("not valid json").is_err());
    }

    #[test]
    fn inserts_markdown_image_after_chosen_h2_section() {
        let md = "# 标题\n\n导语\n\n## 第一节\n内容一\n\n## 第二节\n内容二\n\n## 第三节\n内容三";
        let out = insert_markdown_image_after_section(md, Some(0), "![图1](http://x/1)");
        let idx_img = out.find("![图1]").unwrap();
        let idx_s2 = out.find("## 第二节").unwrap();
        assert!(out.find("内容一").unwrap() < idx_img && idx_img < idx_s2);

        let end_out = insert_markdown_image_after_section(md, None, "![图末](http://x/2)");
        assert!(end_out.trim_end().ends_with("![图末](http://x/2)"));

        let last_sec = insert_markdown_image_after_section(md, Some(2), "![图3](http://x/3)");
        assert!(last_sec.trim_end().ends_with("![图3](http://x/3)"));
    }

    #[test]
    fn splits_markdown_blocks_and_replaces_target_preserving_other_bytes() {
        let md = "# 主标题\n\n第一段文字保留原样。\n\n## 小节一\n\n> 引用段落\n> 第二行引用\n\n```rust\nfn main() {\n    // 代码块内空行不拆块\n\n    println!(\"ok\");\n}\n```\n\n第二段需要微调。\n\n![配图](http://127.0.0.1:8088/api/v1/runs/1/illustrations/2)\n";
        let blocks = split_markdown_blocks(md);
        assert_eq!(blocks.len(), 7);
        assert_eq!(blocks[0].kind, "heading");
        assert_eq!(blocks[1].kind, "paragraph");
        assert_eq!(blocks[2].kind, "heading");
        assert_eq!(blocks[3].kind, "quote");
        assert_eq!(blocks[4].kind, "code");
        assert_eq!(blocks[5].kind, "paragraph");
        assert_eq!(blocks[6].kind, "image");

        let patched = replace_markdown_block(md, 5, "第二段已精准改写得更口语。").expect("patch block 5");
        assert!(patched.contains("第二段已精准改写得更口语。"));
        assert!(!patched.contains("第二段需要微调。"));
        // Untouched prefix & suffix must be byte-for-byte identical.
        assert_eq!(&patched[..blocks[5].byte_start], &md[..blocks[5].byte_start]);
        assert!(patched.ends_with(&md[blocks[5].byte_end..]));
        assert!(replace_markdown_block(md, 99, "nope").is_err());
    }

    #[test]
    fn enforces_xhs_20_unit_title_limit() {
        assert_eq!(xhs_title_units("AI工具"), 3.0); // A(0.5)+I(0.5)+工(1)+具(1)
        assert_eq!(xhs_title_units("2026效率指南"), 6.0); // 4*0.5 + 4*1.0
        let short = "极简书房5法则，专注力翻倍";
        assert!(xhs_title_units(short) <= 20.0);
        assert_eq!(enforce_xhs_title_limit(short, 20.0), short);

        let too_long = "这是一条非常非常非常长而且明显超过二十个汉字单位限制的小红书测试标题";
        let trimmed = enforce_xhs_title_limit(too_long, 20.0);
        assert!(xhs_title_units(&trimmed) <= 20.0);
        assert!(!trimmed.is_empty());
    }
}

/// Computes Xiaohongshu character units: ASCII characters count as 0.5, non-ASCII (e.g. CJK) as 1.0.
pub fn xhs_title_units(s: &str) -> f32 {
    s.chars()
        .map(|c| if c.is_ascii() { 0.5 } else { 1.0 })
        .sum()
}

/// Trims a Xiaohongshu note title cleanly within `max_units` (default platform cap: 20.0 units)
/// without splitting UTF-8 code points or leaving dangling punctuation.
pub fn enforce_xhs_title_limit(title: &str, max_units: f32) -> String {
    let cleaned = title.trim().replace(['\r', '\n'], " ");
    if xhs_title_units(&cleaned) <= max_units {
        return cleaned;
    }
    let mut out = String::new();
    let mut used = 0.0f32;
    for ch in cleaned.chars() {
        let w = if ch.is_ascii() { 0.5 } else { 1.0 };
        if used + w > max_units {
            break;
        }
        out.push(ch);
        used += w;
    }
    out.trim_end_matches(['，', '、', '：', ':', ',', ' ', '-', '—'])
        .to_string()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct MarkdownBlock {
    pub index: usize,
    pub kind: String,
    pub byte_start: usize,
    pub byte_end: usize,
    pub raw: String,
}

fn is_ordered_list_line(trimmed: &str) -> bool {
    let bytes = trimmed.as_bytes();
    let mut i = 0;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    i > 0 && i + 1 < bytes.len() && bytes[i] == b'.' && bytes[i + 1] == b' '
}

fn is_unordered_list_line(trimmed: &str) -> bool {
    trimmed.starts_with("- ") || trimmed.starts_with("* ")
}

fn is_image_line(trimmed: &str) -> bool {
    trimmed.starts_with("![") && trimmed.contains("](") && trimmed.ends_with(')')
}

fn is_hr_line(trimmed: &str) -> bool {
    (trimmed.len() >= 3 && trimmed.bytes().all(|b| b == b'-'))
        || (trimmed.len() >= 3 && trimmed.bytes().all(|b| b == b'*'))
}

fn is_special_block_start(lines: &[(usize, usize, &str)], idx: usize) -> bool {
    let t = lines[idx].2.trim();
    t.is_empty()
        || t.starts_with("```")
        || is_image_line(t)
        || t.starts_with("# ")
        || t.starts_with("## ")
        || t.starts_with("### ")
        || is_hr_line(t)
        || t.starts_with("> ")
        || is_unordered_list_line(t)
        || is_ordered_list_line(t)
        || (t.starts_with('|') && idx + 1 < lines.len() && lines[idx + 1].2.trim().starts_with('|'))
}

/// Splits Markdown into structural blocks with exact byte spans so surgical edits
/// preserve every untouched block byte-for-byte.
pub fn split_markdown_blocks(markdown: &str) -> Vec<MarkdownBlock> {
    let mut lines: Vec<(usize, usize, &str)> = Vec::new();
    let mut pos = 0usize;
    for chunk in markdown.split_inclusive('\n') {
        let len = chunk.len();
        let trimmed_nl = chunk.trim_end_matches(&['\r', '\n'][..]);
        lines.push((pos, pos + trimmed_nl.len(), trimmed_nl));
        pos += len;
    }
    if pos < markdown.len() {
        let tail = &markdown[pos..];
        lines.push((pos, markdown.len(), tail));
    }

    let mut blocks = Vec::new();
    let mut i = 0usize;
    while i < lines.len() {
        let (start, end, line_str) = lines[i];
        let t = line_str.trim();
        if t.is_empty() {
            i += 1;
            continue;
        }

        let (kind, block_end) = if t.starts_with("```") {
            i += 1;
            while i < lines.len() && !lines[i].2.trim().starts_with("```") {
                i += 1;
            }
            let b_end = if i < lines.len() {
                let e = lines[i].1;
                i += 1;
                e
            } else {
                lines.last().map(|l| l.1).unwrap_or(end)
            };
            ("code", b_end)
        } else if is_image_line(t) {
            i += 1;
            ("image", end)
        } else if t.starts_with("# ") || t.starts_with("## ") || t.starts_with("### ") {
            i += 1;
            ("heading", end)
        } else if is_hr_line(t) {
            i += 1;
            ("hr", end)
        } else if t.starts_with("> ") {
            let mut b_end = end;
            i += 1;
            while i < lines.len() && lines[i].2.trim().starts_with("> ") {
                b_end = lines[i].1;
                i += 1;
            }
            ("quote", b_end)
        } else if t.starts_with('|') && i + 1 < lines.len() && lines[i + 1].2.trim().starts_with('|') {
            let mut b_end = end;
            i += 1;
            while i < lines.len() && lines[i].2.trim().starts_with('|') {
                b_end = lines[i].1;
                i += 1;
            }
            ("table", b_end)
        } else if is_unordered_list_line(t) {
            let mut b_end = end;
            i += 1;
            while i < lines.len() && is_unordered_list_line(lines[i].2.trim()) {
                b_end = lines[i].1;
                i += 1;
            }
            ("list", b_end)
        } else if is_ordered_list_line(t) {
            let mut b_end = end;
            i += 1;
            while i < lines.len() && is_ordered_list_line(lines[i].2.trim()) {
                b_end = lines[i].1;
                i += 1;
            }
            ("list", b_end)
        } else {
            let mut b_end = end;
            i += 1;
            while i < lines.len() && !is_special_block_start(&lines, i) {
                b_end = lines[i].1;
                i += 1;
            }
            ("paragraph", b_end)
        };

        let index = blocks.len();
        blocks.push(MarkdownBlock {
            index,
            kind: kind.into(),
            byte_start: start,
            byte_end: block_end,
            raw: markdown[start..block_end].to_string(),
        });
    }
    blocks
}

/// Replaces only the target block at `block_index`, keeping every byte outside it untouched.
pub fn replace_markdown_block(
    markdown: &str,
    block_index: usize,
    replacement: &str,
) -> Result<String, String> {
    let blocks = split_markdown_blocks(markdown);
    let target = blocks
        .get(block_index)
        .ok_or_else(|| format!("段落索引 {block_index} 超出范围（共 {} 个块）", blocks.len()))?;
    let rep = replacement.trim();
    if rep.is_empty() {
        return Err("替换内容不能为空".into());
    }
    let mut out = String::with_capacity(markdown.len() + rep.len());
    out.push_str(&markdown[..target.byte_start]);
    out.push_str(rep);
    out.push_str(&markdown[target.byte_end..]);
    Ok(out)
}

/// Inserts a Markdown image block right after the 0-based `## ` heading section
/// (just before the next `## ` heading), or appends at the end when `section_idx` is `None`.
pub fn insert_markdown_image_after_section(
    markdown: &str,
    section_idx: Option<usize>,
    md_img: &str,
) -> String {
    let img_block = md_img.trim();
    let Some(target) = section_idx else {
        return format!("{}\n\n{img_block}\n", markdown.trim_end());
    };
    let h2_lines: Vec<usize> = markdown
        .lines()
        .enumerate()
        .filter(|(_, l)| l.starts_with("## "))
        .map(|(i, _)| i)
        .collect();
    if target >= h2_lines.len() {
        return format!("{}\n\n{img_block}\n", markdown.trim_end());
    }
    let lines: Vec<&str> = markdown.lines().collect();
    let insert_before = h2_lines.get(target + 1).copied().unwrap_or(lines.len());
    let mut before = lines[..insert_before].to_vec();
    while before.last().is_some_and(|l| l.trim().is_empty()) {
        before.pop();
    }
    let after = &lines[insert_before..];
    if after.is_empty() {
        format!("{}\n\n{img_block}\n", before.join("\n"))
    } else {
        format!("{}\n\n{img_block}\n\n{}", before.join("\n"), after.join("\n"))
    }
}

pub const REVIEWER_PREFIX: &str = r#"你是严谨的事实核验与去 AI 味审校编辑。只输出合法 JSON 对象，不要附加解释文字：
{
  "verdict": "pass" | "revise",
  "issues": [
    { "type": "unsupported_claim|ai_tone|contradiction|style", "excerpt": "原文短句", "reason": "具体问题与建议" }
  ],
  "summary": "一句话审校结论（不超过60字）"
}
检查项：
1. unsupported_claim：超出冻结证据包范围的事实断言、数据或未标注 [E#] 的关键论断。
2. contradiction：与证据包原文数值、口径或结论相反的表述。
3. ai_tone：模板过渡词（如「此外」「值得注意的是」「综上所述」「由此可见」）、空泛拔高。
若无明显问题则 verdict 为 "pass"，issues 为 []。"#;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VerifyIssue {
    #[serde(rename = "type", default)]
    pub issue_type: String,
    #[serde(default)]
    pub excerpt: String,
    #[serde(default)]
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VerifyReport {
    #[serde(default = "default_verify_verdict")]
    pub verdict: String,
    #[serde(default)]
    pub issues: Vec<VerifyIssue>,
    #[serde(default)]
    pub summary: String,
}

fn default_verify_verdict() -> String {
    "pass".into()
}

pub fn parse_verify_report(raw: &str) -> Result<VerifyReport, serde_json::Error> {
    let trimmed = raw.trim();
    let stripped = trimmed
        .strip_prefix("```json")
        .or_else(|| trimmed.strip_prefix("```"))
        .map(str::trim)
        .and_then(|s| s.strip_suffix("```"))
        .map(str::trim)
        .unwrap_or(trimmed);
    serde_json::from_str::<VerifyReport>(stripped)
}
