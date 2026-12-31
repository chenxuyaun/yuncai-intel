use crate::state::GatewayState;
use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Json},
};
use chrono::Utc;
use domain_core::{
    audit_article_citations, replace_markdown_block, split_markdown_blocks, ArticleDraft,
};
use ports::{ImageGenPort, ImageGenRequest, KnowledgeStorePort, LlmPort, LlmRequest, ModelRole};
use serde::Deserialize;
use shared_kernel::{default_tenant_id, sha256_hex};
use uuid::Uuid;

#[derive(Debug, Deserialize)]
pub struct PatchBlockDto {
    pub block_index: usize,
    pub instruction: String,
    #[serde(default)]
    pub direct_replacement: Option<String>,
    #[serde(default)]
    pub record_in_chat: Option<bool>,
}

#[derive(Debug, Deserialize)]
pub struct RegenImageDto {
    #[serde(default)]
    pub prompt: Option<String>,
    #[serde(default)]
    pub size: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct FillSlotDto {
    pub index: usize,
    #[serde(default)]
    pub caption: Option<String>,
    #[serde(default)]
    pub prompt: Option<String>,
}

fn detect_image_ct(bytes: &[u8]) -> &'static str {
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        "image/jpeg"
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        "image/webp"
    } else {
        "image/png"
    }
}

fn strip_outer_markdown_fences(raw: &str) -> String {
    let t = raw.trim();
    if let Some(rest) = t.strip_prefix("```markdown").or_else(|| t.strip_prefix("```md"))
        && let Some(inner) = rest.trim().strip_suffix("```")
    {
        return inner.trim().to_string();
    }
    t.to_string()
}

pub fn is_image_insert_instruction(instruction: &str) -> bool {
    let s = instruction.trim().to_lowercase();
    if s.is_empty() {
        return false;
    }
    if ["删", "去掉", "移除", "不要图", "不用图", "取消图", "remove", "delete"]
        .iter()
        .any(|kw| s.contains(kw))
    {
        return false;
    }
    let has_img_noun = [
        "配图", "插图", "示意图", "概念图", "流程图", "架构图", "一张图", "个图", "张图", "图片", "图解", "illustration", "image",
    ]
    .iter()
    .any(|kw| s.contains(kw));
    let has_add_verb = [
        "加", "增", "添", "插", "配一", "配张", "配个", "画", "生", "补", "来", "做", "放", "add", "insert", "generate",
    ]
    .iter()
    .any(|kw| s.contains(kw));
    has_img_noun && has_add_verb
}

pub async fn get_run_messages(
    State(st): State<GatewayState>,
    Path(run_id): Path<Uuid>,
) -> impl IntoResponse {
    match st
        .pg
        .list_chat_messages_for_run(default_tenant_id(), run_id, 120)
        .await
    {
        Ok(messages) => (
            StatusCode::OK,
            Json(serde_json::json!({ "run_id": run_id, "messages": messages })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

pub async fn list_article_revisions(
    State(st): State<GatewayState>,
    Path(run_id): Path<Uuid>,
) -> impl IntoResponse {
    match st
        .pg
        .list_article_revisions(default_tenant_id(), run_id, 30)
        .await
    {
        Ok(revisions) => (
            StatusCode::OK,
            Json(serde_json::json!({
                "run_id": run_id,
                "count": revisions.len(),
                "revisions": revisions
            })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

/// Core reusable surgical block edit: rewrites ONLY `block_index`, saves prior version
/// into `article_revisions` for 1-click Undo, and preserves every untouched byte identically.
pub async fn apply_block_patch(
    st: &GatewayState,
    actor: &str,
    run_id: Uuid,
    block_index: usize,
    instruction: &str,
    direct_replacement: Option<&str>,
    record_in_chat: bool,
) -> Result<serde_json::Value, (StatusCode, String)> {
    let mut run = st
        .pg
        .get_run(run_id)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "任务不存在".to_string()))?;

    let prev_article = run
        .article
        .clone()
        .ok_or_else(|| (StatusCode::BAD_REQUEST, "当前任务尚未生成文章，无法局部修改".to_string()))?;

    let blocks = split_markdown_blocks(&prev_article.markdown);
    let target = blocks.get(block_index).ok_or_else(|| {
        (
            StatusCode::BAD_REQUEST,
            format!("段落索引 {block_index} 无效（文章共 {} 个段落块）", blocks.len()),
        )
    })?;

    let instr = instruction.trim();
    if instr.is_empty() && direct_replacement.map(str::trim).unwrap_or("").is_empty() {
        return Err((StatusCode::BAD_REQUEST, "请说明想怎么修改这一段".into()));
    }

    // If user clicked "改这段" and asked to add/generate an illustration, invoke the real ImageGenPort
    // and insert the generated illustration right below the target paragraph (preserving original text!).
    if direct_replacement.map(str::trim).unwrap_or("").is_empty() && is_image_insert_instruction(instr) {
        if !st.router.has_ready_provider(ModelRole::Image).await {
            return Err((
                StatusCode::SERVICE_UNAVAILABLE,
                "未配置可用生图服务，请先在设置中配置配图模型后再添加配图".into(),
            ));
        }
        let Some(seaweed) = &st.seaweed else {
            return Err((
                StatusCode::SERVICE_UNAVAILABLE,
                "未配置 SEAWEEDFS_S3_URL，无法保存配图".into(),
            ));
        };
        let snippet: String = target.raw.replace('\n', " ").chars().take(180).collect();
        let img_prompt = format!(
            "极简现代信息概念插画，清晰呈现段落核心意象：「{}」。用户补充要求：{}。构图清爽留白，柔和高级色调，无任何文字、无字母、无水印",
            snippet, instr
        );
        let img = st
            .router
            .generate(ImageGenRequest {
                prompt: img_prompt,
                size: "1024x576".into(),
                style_hint: None,
            })
            .await
            .map_err(|e| (StatusCode::BAD_GATEWAY, format!("生成正文配图失败：{e}")))?;

        let ct = detect_image_ct(&img.bytes);
        let image_id = Uuid::now_v7();
        let key = format!("{}/illustrations/{run_id}/{image_id}", run.tenant_id);
        seaweed
            .put_raw_object(&key, ct, &img.bytes)
            .await
            .map_err(|e| (StatusCode::BAD_GATEWAY, format!("保存配图失败：{e}")))?;

        let policy = st.router.policy().await;
        let base_url = policy.public_base_url.unwrap_or_else(|| {
            let bind_addr = std::env::var("GATEWAY_BIND_ADDR").unwrap_or_else(|_| "127.0.0.1:8088".into());
            format!("http://{bind_addr}")
        });
        let img_url = format!("{base_url}/api/v1/runs/{run_id}/illustrations/{image_id}");
        let alt: String = target
            .raw
            .trim_start_matches('#')
            .trim()
            .chars()
            .take(16)
            .collect();
        let md_img = format!("![{}配图]({})", if alt.is_empty() { "正文" } else { alt.as_str() }, img_url);
        let combined_block = format!("{}\n\n{}", target.raw.trim_end(), md_img);
        let patched_md = replace_markdown_block(&prev_article.markdown, block_index, &combined_block)
            .map_err(|e| (StatusCode::BAD_REQUEST, e))?;

        let _ = st
            .pg
            .push_article_revision(
                run.tenant_id,
                run.id,
                &prev_article.title,
                &prev_article.markdown,
                &prev_article.article_sha256,
                &format!("第 {} 段后插入配图", block_index + 1),
            )
            .await;

        let new_hash = sha256_hex(patched_md.as_bytes());
        run.usage.tool_calls_used += 1;
        run.usage.cost_usd += img.estimated_cost_usd;
        run.article = Some(ArticleDraft {
            id: prev_article.id,
            run_id: run.id,
            topic_id: run.topic_id,
            title: prev_article.title.clone(),
            markdown: patched_md,
            article_sha256: new_hash.clone(),
            valid_citations: prev_article.valid_citations.clone(),
            invalid_citations: prev_article.invalid_citations.clone(),
            citation_coverage: prev_article.citation_coverage,
            created_at: Utc::now(),
        });
        run.status = "awaiting_human_approval".into();
        run.updated_at = Utc::now();
        st.pg
            .upsert_run(&run)
            .await
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

        let _ = st
            .pg
            .append_audit_chain(
                run.tenant_id,
                actor,
                "illustration_generated",
                prev_article.id,
                serde_json::json!({
                    "image_id": image_id,
                    "after_block": block_index,
                    "bytes": img.bytes.len(),
                    "content_type": ct,
                    "via": "block_patch_image",
                }),
            )
            .await;

        if record_in_chat {
            let session_key = format!("run:{}", run.id);
            let excerpt: String = target.raw.chars().take(28).collect();
            let _ = st
                .pg
                .insert_chat_message(
                    run.tenant_id,
                    &session_key,
                    Some(run.id),
                    "user",
                    &format!("第 {} 段（「{}…」）：{}", block_index + 1, excerpt, instr),
                    serde_json::json!({ "block_index": block_index }),
                )
                .await;
            let _ = st
                .pg
                .insert_chat_message(
                    run.tenant_id,
                    &session_key,
                    Some(run.id),
                    "assistant",
                    &format!("已经为第 {} 段生成了一张配图并插在段落下方，原文内容保持不变。不满意可以点配图右上角「重画这张」或顶部「撤回上一版」。", block_index + 1),
                    serde_json::json!({
                        "tools": [{ "tool": "intel_generate_illustration", "ok": true, "summary": format!("为第 {} 段生成配图", block_index + 1) }]
                    }),
                )
                .await;
        }

        let rev_count = st
            .pg
            .list_article_revisions(run.tenant_id, run.id, 30)
            .await
            .map(|v| v.len())
            .unwrap_or(1);

        return Ok(serde_json::json!({
            "ok": true,
            "run_id": run.id,
            "block_index": block_index,
            "image_id": image_id,
            "preview_url": format!("/api/v1/runs/{run_id}/illustrations/{image_id}"),
            "new_sha256": new_hash,
            "revision_count": rev_count,
            "summary": format!("已为第 {} 段生成并插入配图", block_index + 1)
        }));
    }

    let (replacement_text, llm_cost, model_label) = if let Some(direct) =
        direct_replacement.map(str::trim).filter(|s| !s.is_empty())
    {
        (direct.to_string(), 0.0, "manual".to_string())
    } else {
        if !st.router.has_ready_provider(ModelRole::Draft).await {
            return Err((
                StatusCode::SERVICE_UNAVAILABLE,
                "未配置可用写作大模型，无法自动改写这段内容".into(),
            ));
        }
        let prev_ctx = block_index
            .checked_sub(1)
            .and_then(|i| blocks.get(i))
            .map(|b| b.raw.as_str())
            .unwrap_or("（无上文，这是开头）");
        let next_ctx = blocks
            .get(block_index + 1)
            .map(|b| b.raw.as_str())
            .unwrap_or("（无下文，这是结尾）");
        let evidence_hint = run
            .evidence_bundle
            .as_ref()
            .map(|b| {
                b.items
                    .iter()
                    .take(12)
                    .map(|e| format!("[{}] {}：“{}”", e.ref_code, e.source_title, e.verbatim_quote))
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .unwrap_or_default();

        let sys_prefix = "你是精准的中文专栏文字编辑。你的唯一任务是只改写【目标段落】这一块内容。\n\
铁律：\n\
1. 只输出改写后的这一块 Markdown 文本，不要输出上文、下文、解释、前后引号或额外标题。\n\
2. 保持原块的 Markdown 结构类型（如原本是 ## 标题就保持 ## 标题，原本是普通段落就输出普通段落，原本是列表就保持列表）。\n\
3. 严禁编造冻结证据包里不存在的数字或事实；如引用事实，保留原有 [E#] 编号。\n\
4. 行文自然克制，不堆砌「值得注意的是」「综上所述」等模板 AI 腔。\n\
5. 严禁凭空编造 ![...](...) 图片语法或虚构任何图片链接。";

        let user_prompt = [
            format!("【文章标题】\n{}", prev_article.title),
            if evidence_hint.is_empty() {
                String::new()
            } else {
                format!("【可用证据（不可编造超出范围的数据）】\n{evidence_hint}")
            },
            format!("【紧邻上文（仅供参考衔接，严禁输出）】\n{prev_ctx}"),
            format!("【目标段落（仅改写这一块，类型：{}）】\n{}", target.kind, target.raw),
            format!("【紧邻下文（仅供参考衔接，严禁输出）】\n{next_ctx}"),
            format!("【用户修改要求】\n{instr}"),
        ]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");

        let policy = st.router.policy().await;
        let pref_block = policy.writing_preferences_block();
        let sys_with_prefs = if pref_block.is_empty() {
            sys_prefix.to_string()
        } else {
            format!("{sys_prefix}\n\n{pref_block}")
        };
        let resp = st
            .router
            .complete(LlmRequest {
                role: ModelRole::Draft,
                static_system_prefix: sys_with_prefs,
                user_prompt,
                temperature: policy.reviser_temperature,
                json_mode: false,
                prefer_pro: true,
            })
            .await
            .map_err(|e| (StatusCode::BAD_GATEWAY, format!("局部改写失败：{e}")))?;

        run.usage.turns_used += 1;
        run.usage.input_tokens += resp.input_tokens;
        run.usage.cached_input_tokens += resp.cached_input_tokens;
        run.usage.output_tokens += resp.output_tokens;
        run.usage.cost_usd += resp.cost_usd;

        let cleaned = strip_outer_markdown_fences(&resp.content);
        if cleaned.is_empty() {
            return Err((StatusCode::BAD_GATEWAY, "模型返回空内容，已保留原文".into()));
        }
        if cleaned.contains("![") && !cleaned.contains("/api/v1/runs/") {
            return Err((
                StatusCode::BAD_REQUEST,
                "纯文字改写不能直接生成图片，请输入「增加一个配图」让我调用生图模型为您生成真配图".into(),
            ));
        }
        (cleaned, resp.cost_usd, format!("{}/{}", resp.provider_id, resp.model))
    };

    let patched_md = replace_markdown_block(&prev_article.markdown, block_index, &replacement_text)
        .map_err(|e| (StatusCode::BAD_REQUEST, e))?;

    let reason = format!(
        "局部改写第 {} 块：{}",
        block_index + 1,
        instr.chars().take(36).collect::<String>()
    );
    let _ = st
        .pg
        .push_article_revision(
            run.tenant_id,
            run.id,
            &prev_article.title,
            &prev_article.markdown,
            &prev_article.article_sha256,
            &reason,
        )
        .await;

    let new_title = patched_md
        .lines()
        .find(|l| !l.trim().is_empty())
        .map(|l| l.trim_start_matches('#').trim().to_string())
        .unwrap_or_else(|| prev_article.title.clone());
    let (valid_citations, invalid_citations, citation_coverage) = if let Some(bundle) = &run.evidence_bundle {
        let audit = audit_article_citations(&patched_md, bundle);
        (audit.valid_refs, audit.invalid_refs, audit.coverage)
    } else {
        (Vec::new(), Vec::new(), 1.0)
    };
    let new_hash = sha256_hex(patched_md.as_bytes());

    run.article = Some(ArticleDraft {
        id: prev_article.id,
        run_id: run.id,
        topic_id: run.topic_id,
        title: new_title,
        markdown: patched_md,
        article_sha256: new_hash.clone(),
        valid_citations,
        invalid_citations,
        citation_coverage,
        created_at: Utc::now(),
    });
    run.status = "awaiting_human_approval".into();
    run.updated_at = Utc::now();
    st.pg
        .upsert_run(&run)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let _ = st
        .pg
        .append_audit_chain(
            run.tenant_id,
            actor,
            "article_block_patched",
            prev_article.id,
            serde_json::json!({
                "block_index": block_index,
                "block_kind": target.kind,
                "prev_sha256": prev_article.article_sha256,
                "new_sha256": new_hash,
                "model": model_label,
            }),
        )
        .await;

    if record_in_chat {
        let session_key = format!("run:{}", run.id);
        let excerpt: String = target.raw.chars().take(28).collect();
        let _ = st
            .pg
            .insert_chat_message(
                run.tenant_id,
                &session_key,
                Some(run.id),
                "user",
                &format!("修改第 {} 段（「{}…」）：{}", block_index + 1, excerpt, instr),
                serde_json::json!({ "block_index": block_index }),
            )
            .await;
        let _ = st
            .pg
            .insert_chat_message(
                run.tenant_id,
                &session_key,
                Some(run.id),
                "assistant",
                &format!("已精准修改第 {} 段，文章其余部分保持原样。如果不满意，可以点右上角「撤回上一版」恢复。", block_index + 1),
                serde_json::json!({
                    "tools": [{ "tool": "intel_edit_block", "ok": true, "summary": format!("局部改写第 {} 段", block_index + 1) }]
                }),
            )
            .await;
    }

    let rev_count = st
        .pg
        .list_article_revisions(run.tenant_id, run.id, 30)
        .await
        .map(|v| v.len())
        .unwrap_or(1);

    Ok(serde_json::json!({
        "ok": true,
        "run_id": run.id,
        "block_index": block_index,
        "previous_block": target.raw,
        "updated_block": replacement_text,
        "new_sha256": new_hash,
        "revision_count": rev_count,
        "cost_usd": llm_cost,
        "model": model_label,
        "summary": format!("已精准改写第 {} 段，其余段落保持原样（支持一键撤回）", block_index + 1)
    }))
}

pub async fn patch_article_block(
    State(st): State<GatewayState>,
    Path(run_id): Path<Uuid>,
    Json(body): Json<PatchBlockDto>,
) -> impl IntoResponse {
    match apply_block_patch(
        &st,
        "editor_user",
        run_id,
        body.block_index,
        &body.instruction,
        body.direct_replacement.as_deref(),
        body.record_in_chat.unwrap_or(true),
    )
    .await
    {
        Ok(val) => (StatusCode::OK, Json(val)).into_response(),
        Err((code, msg)) => (code, Json(serde_json::json!({ "error": msg }))).into_response(),
    }
}

pub async fn apply_article_undo(
    st: &GatewayState,
    actor: &str,
    run_id: Uuid,
) -> Result<serde_json::Value, (StatusCode, String)> {
    let mut run = st
        .pg
        .get_run(run_id)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "任务不存在".to_string()))?;

    let Some((rev_id, title, markdown, _sha, reason)) = st
        .pg
        .pop_latest_article_revision(run.tenant_id, run.id)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    else {
        return Err((StatusCode::CONFLICT, "没有可撤回的上一版记录".into()));
    };

    let (valid_citations, invalid_citations, citation_coverage) = if let Some(bundle) = &run.evidence_bundle {
        let audit = audit_article_citations(&markdown, bundle);
        (audit.valid_refs, audit.invalid_refs, audit.coverage)
    } else {
        (Vec::new(), Vec::new(), 1.0)
    };
    let article_id = run.article.as_ref().map(|a| a.id).unwrap_or_else(Uuid::now_v7);
    let restored_hash = sha256_hex(markdown.as_bytes());
    run.article = Some(ArticleDraft {
        id: article_id,
        run_id: run.id,
        topic_id: run.topic_id,
        title,
        markdown,
        article_sha256: restored_hash.clone(),
        valid_citations,
        invalid_citations,
        citation_coverage,
        created_at: Utc::now(),
    });
    run.status = "awaiting_human_approval".into();
    run.updated_at = Utc::now();
    st.pg
        .upsert_run(&run)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let _ = st
        .pg
        .append_audit_chain(
            run.tenant_id,
            actor,
            "article_undone",
            article_id,
            serde_json::json!({ "restored_revision_id": rev_id, "restored_sha256": restored_hash, "undone_reason": reason }),
        )
        .await;

    let remaining = st
        .pg
        .list_article_revisions(run.tenant_id, run.id, 30)
        .await
        .map(|v| v.len())
        .unwrap_or(0);

    Ok(serde_json::json!({
        "ok": true,
        "run_id": run.id,
        "restored_sha256": restored_hash,
        "remaining_revisions": remaining,
        "summary": format!("已撤回至上一版本（剩余 {remaining} 个可撤回版本）")
    }))
}

pub async fn undo_article(
    State(st): State<GatewayState>,
    Path(run_id): Path<Uuid>,
) -> impl IntoResponse {
    match apply_article_undo(&st, "editor_user", run_id).await {
        Ok(val) => (StatusCode::OK, Json(val)).into_response(),
        Err((code, msg)) => (code, Json(serde_json::json!({ "error": msg }))).into_response(),
    }
}

/// Regenerates ONLY one inline article illustration in-place: writes a fresh `new_image_id`
/// to SeaweedFS, records the prior Markdown to `article_revisions` (so Undo restores the old image too),
/// and replaces only that single image reference.
pub async fn regenerate_illustration(
    State(st): State<GatewayState>,
    Path((run_id, old_image_id)): Path<(Uuid, Uuid)>,
    body: Option<Json<RegenImageDto>>,
) -> impl IntoResponse {
    if !st.router.has_ready_provider(ModelRole::Image).await {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({ "error": "未配置可用生图服务（image 角色）" })),
        )
            .into_response();
    }
    let Some(seaweed) = &st.seaweed else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({ "error": "未配置 SEAWEEDFS_S3_URL" })),
        )
            .into_response();
    };
    let mut run = match st.pg.get_run(run_id).await {
        Ok(Some(r)) => r,
        Ok(None) => return (StatusCode::NOT_FOUND, Json(serde_json::json!({ "error": "任务不存在" }))).into_response(),
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": e.to_string() }))).into_response(),
    };
    let Some(prev_article) = run.article.clone() else {
        return (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "error": "任务无文章内容" }))).into_response();
    };
    let old_marker = format!("/illustrations/{old_image_id}");
    if !prev_article.markdown.contains(&old_marker) {
        return (StatusCode::NOT_FOUND, Json(serde_json::json!({ "error": "文章中未找到该配图引用" }))).into_response();
    }

    let dto = body.map(|b| b.0).unwrap_or(RegenImageDto { prompt: None, size: None });
    let prompt = dto
        .prompt
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .unwrap_or_else(|| {
            format!(
                "极简扁平概念配图，换一个构图与视角，无任何文字与水印，主题「{}」，清爽干净专业出版质感",
                prev_article.title
            )
        });
    let size = dto.size.as_deref().unwrap_or("1024x576");

    let img = match st
        .router
        .generate(ImageGenRequest {
            prompt,
            size: size.to_string(),
            style_hint: None,
        })
        .await
    {
        Ok(r) => r,
        Err(e) => return (StatusCode::BAD_GATEWAY, Json(serde_json::json!({ "error": e.to_string() }))).into_response(),
    };

    let ct = detect_image_ct(&img.bytes);
    let new_image_id = Uuid::now_v7();
    let key = format!("{}/illustrations/{run_id}/{new_image_id}", run.tenant_id);
    if let Err(e) = seaweed.put_raw_object(&key, ct, &img.bytes).await {
        return (StatusCode::BAD_GATEWAY, Json(serde_json::json!({ "error": e.to_string() }))).into_response();
    }

    let _ = st
        .pg
        .push_article_revision(
            run.tenant_id,
            run.id,
            &prev_article.title,
            &prev_article.markdown,
            &prev_article.article_sha256,
            "重画正文配图",
        )
        .await;

    let new_marker = format!("/illustrations/{new_image_id}");
    let updated_md = prev_article.markdown.replace(&old_marker, &new_marker);
    let new_hash = sha256_hex(updated_md.as_bytes());
    if let Some(art) = run.article.as_mut() {
        art.markdown = updated_md;
        art.article_sha256 = new_hash.clone();
        art.created_at = Utc::now();
    }
    run.usage.tool_calls_used += 1;
    run.usage.cost_usd += img.estimated_cost_usd;
    run.status = "awaiting_human_approval".into();
    run.updated_at = Utc::now();
    if let Err(e) = st.pg.upsert_run(&run).await {
        return (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": e.to_string() }))).into_response();
    }

    let _ = st
        .pg
        .append_audit_chain(
            run.tenant_id,
            "editor_user",
            "illustration_regenerated",
            prev_article.id,
            serde_json::json!({
                "old_image_id": old_image_id,
                "new_image_id": new_image_id,
                "bytes": img.bytes.len(),
                "content_type": ct,
            }),
        )
        .await;

    (
        StatusCode::OK,
        Json(serde_json::json!({
            "ok": true,
            "run_id": run.id,
            "old_image_id": old_image_id,
            "new_image_id": new_image_id,
            "preview_url": format!("/api/v1/runs/{run_id}/illustrations/{new_image_id}"),
            "new_sha256": new_hash,
        })),
    )
        .into_response()
}

/// Regenerates ONLY one card/slot image in an `image_batch` or `xhs_card` run without touching other slots.
pub async fn regenerate_studio_image(
    State(st): State<GatewayState>,
    Path((run_id, old_image_id)): Path<(Uuid, Uuid)>,
    body: Option<Json<RegenImageDto>>,
) -> impl IntoResponse {
    if !st.router.has_ready_provider(ModelRole::Image).await {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({ "error": "未配置可用生图服务（image 角色）" })),
        )
            .into_response();
    }
    let Some(seaweed) = &st.seaweed else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({ "error": "未配置 SEAWEEDFS_S3_URL" })),
        )
            .into_response();
    };
    let mut run = match st.pg.get_run(run_id).await {
        Ok(Some(r)) => r,
        Ok(None) => return (StatusCode::NOT_FOUND, Json(serde_json::json!({ "error": "任务不存在" }))).into_response(),
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": e.to_string() }))).into_response(),
    };
    let Some(art) = run.artifact_json.as_mut() else {
        return (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "error": "任务无图片产物" }))).into_response();
    };
    let target_str = old_image_id.to_string();
    let Some(slot_pos) = art
        .get("images")
        .and_then(|v| v.as_array())
        .and_then(|arr| arr.iter().position(|im| im.get("image_id").and_then(|x| x.as_str()) == Some(target_str.as_str())))
    else {
        return (StatusCode::NOT_FOUND, Json(serde_json::json!({ "error": "未找到目标图片槽位" }))).into_response();
    };

    let dto = body.map(|b| b.0).unwrap_or(RegenImageDto { prompt: None, size: None });
    let orig_prompt = art["images"][slot_pos]
        .get("prompt")
        .and_then(|v| v.as_str())
        .unwrap_or(&run.objective)
        .to_string();
    let orig_size = art["images"][slot_pos]
        .get("size")
        .and_then(|v| v.as_str())
        .or_else(|| art.get("size").and_then(|v| v.as_str()))
        .unwrap_or("1024x576")
        .to_string();
    let final_prompt = dto
        .prompt
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .unwrap_or(orig_prompt);
    let final_size = dto
        .size
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .unwrap_or(orig_size);

    let img = match st
        .router
        .generate(ImageGenRequest {
            prompt: final_prompt.clone(),
            size: final_size.clone(),
            style_hint: None,
        })
        .await
    {
        Ok(r) => r,
        Err(e) => return (StatusCode::BAD_GATEWAY, Json(serde_json::json!({ "error": e.to_string() }))).into_response(),
    };

    let ct = detect_image_ct(&img.bytes);
    let new_image_id = Uuid::now_v7();
    let key = format!("{}/studio/{run_id}/{new_image_id}", run.tenant_id);
    let s3_uri = match seaweed.put_raw_object(&key, ct, &img.bytes).await {
        Ok(u) => u,
        Err(e) => return (StatusCode::BAD_GATEWAY, Json(serde_json::json!({ "error": e.to_string() }))).into_response(),
    };

    if let Some(slot) = art
        .get_mut("images")
        .and_then(|v| v.as_array_mut())
        .and_then(|arr| arr.get_mut(slot_pos))
        .and_then(|v| v.as_object_mut())
    {
        slot.insert("image_id".into(), serde_json::json!(new_image_id));
        slot.insert("prompt".into(), serde_json::json!(final_prompt));
        slot.insert("size".into(), serde_json::json!(final_size));
        slot.insert("content_type".into(), serde_json::json!(ct));
        slot.insert("bytes".into(), serde_json::json!(img.bytes.len()));
        slot.insert("s3_uri".into(), serde_json::json!(s3_uri));
        slot.insert("preview_url".into(), serde_json::json!(format!("/api/v1/runs/{run_id}/studio-images/{new_image_id}")));
        slot.insert("provider_id".into(), serde_json::json!(img.provider_id));
        slot.insert("model".into(), serde_json::json!(img.model));
        slot.insert("latency_ms".into(), serde_json::json!(img.latency_ms));
    }

    run.usage.tool_calls_used += 1;
    run.usage.cost_usd += img.estimated_cost_usd;
    run.updated_at = Utc::now();
    if let Err(e) = st.pg.upsert_run(&run).await {
        return (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": e.to_string() }))).into_response();
    }

    let _ = st
        .pg
        .append_audit_chain(
            run.tenant_id,
            "editor_user",
            "studio_image_regenerated",
            run.id,
            serde_json::json!({
                "slot_index": slot_pos + 1,
                "old_image_id": old_image_id,
                "new_image_id": new_image_id,
                "bytes": img.bytes.len(),
            }),
        )
        .await;

    (
        StatusCode::OK,
        Json(serde_json::json!({
            "ok": true,
            "run_id": run.id,
            "slot_index": slot_pos + 1,
            "new_image_id": new_image_id,
            "preview_url": format!("/api/v1/runs/{run_id}/studio-images/{new_image_id}")
        })),
    )
        .into_response()
}

/// Fills a single failed/missing image slot in an `image_batch` or `xhs_card` run without discarding
/// already-generated images. Removes the slot from `failures` and clears `run.error` once all succeed.
pub async fn fill_studio_slot(
    State(st): State<GatewayState>,
    Path(run_id): Path<Uuid>,
    Json(body): Json<FillSlotDto>,
) -> impl IntoResponse {
    if body.index == 0 {
        return (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "error": "图片序号必须 >= 1" }))).into_response();
    }
    if !st.router.has_ready_provider(ModelRole::Image).await {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({ "error": "未配置可用生图服务（image 角色）" })),
        )
            .into_response();
    }
    let Some(seaweed) = &st.seaweed else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({ "error": "未配置 SEAWEEDFS_S3_URL" })),
        )
            .into_response();
    };
    let mut run = match st.pg.get_run(run_id).await {
        Ok(Some(r)) => r,
        Ok(None) => return (StatusCode::NOT_FOUND, Json(serde_json::json!({ "error": "任务不存在" }))).into_response(),
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": e.to_string() }))).into_response(),
    };
    let Some(art) = run.artifact_json.as_mut() else {
        return (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "error": "任务无图片产物" }))).into_response();
    };

    let matched_fail = art
        .get("failures")
        .and_then(|v| v.as_array())
        .and_then(|arr| arr.iter().find(|f| f.get("index").and_then(|x| x.as_u64()) == Some(body.index as u64)))
        .cloned();

    let kind = art
        .get("kind")
        .and_then(|v| v.as_str())
        .unwrap_or(&run.workflow_kind)
        .to_string();
    let default_size = if kind == "xhs_card" { "864x1152" } else { "1024x576" };
    let size = art
        .get("size")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(default_size)
        .to_string();
    let note_title = art
        .get("title")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(&run.objective)
        .to_string();

    let caption = body
        .caption
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .or_else(|| {
            matched_fail
                .as_ref()
                .and_then(|f| f.get("caption"))
                .and_then(|v| v.as_str())
                .filter(|s| !s.trim().is_empty())
                .map(String::from)
        })
        .unwrap_or_else(|| {
            if body.index == 1 && kind == "xhs_card" {
                note_title.clone()
            } else {
                format!("第 {} 张", body.index)
            }
        });

    let prompt = body
        .prompt
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .or_else(|| {
            matched_fail
                .as_ref()
                .and_then(|f| f.get("prompt"))
                .and_then(|v| v.as_str())
                .filter(|s| !s.trim().is_empty())
                .map(String::from)
        })
        .unwrap_or_else(|| {
            if kind == "xhs_card" {
                format!(
                    "竖版 3:4 极简高级小红书封面摄影，主题「{}」，柔和自然光，构图干净留白，真实质感，无任何文字、无水印",
                    note_title
                )
            } else {
                format!("{}，构图干净，高级质感，无文字，无水印", run.objective)
            }
        });

    let img = match st
        .router
        .generate(ImageGenRequest {
            prompt: prompt.clone(),
            size: size.clone(),
            style_hint: None,
        })
        .await
    {
        Ok(r) => r,
        Err(e) => return (StatusCode::BAD_GATEWAY, Json(serde_json::json!({ "error": format!("补画第 {} 张失败：{e}", body.index) }))).into_response(),
    };

    let ct = detect_image_ct(&img.bytes);
    let new_image_id = Uuid::now_v7();
    let key = format!("{}/studio/{run_id}/{new_image_id}", run.tenant_id);
    let s3_uri = match seaweed.put_raw_object(&key, ct, &img.bytes).await {
        Ok(u) => u,
        Err(e) => return (StatusCode::BAD_GATEWAY, Json(serde_json::json!({ "error": e.to_string() }))).into_response(),
    };

    let new_slot = serde_json::json!({
        "image_id": new_image_id,
        "index": body.index,
        "caption": caption,
        "prompt": prompt,
        "size": size,
        "content_type": ct,
        "bytes": img.bytes.len(),
        "s3_uri": s3_uri,
        "preview_url": format!("/api/v1/runs/{run_id}/studio-images/{new_image_id}"),
        "provider_id": img.provider_id,
        "model": img.model,
        "latency_ms": img.latency_ms,
    });

    if let Some(obj) = art.as_object_mut() {
        let mut imgs = obj
            .get("images")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        imgs.retain(|im| im.get("index").and_then(|x| x.as_u64()) != Some(body.index as u64));
        imgs.push(new_slot);
        imgs.sort_by_key(|im| im.get("index").and_then(|x| x.as_u64()).unwrap_or(999));
        let total_ok = imgs.len();
        obj.insert("images".into(), serde_json::Value::Array(imgs));

        let mut fails = obj
            .get("failures")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        fails.retain(|f| f.get("index").and_then(|x| x.as_u64()) != Some(body.index as u64));
        let rem_fail = fails.len();
        obj.insert("failures".into(), serde_json::Value::Array(fails));

        if rem_fail == 0 {
            run.error = None;
        } else {
            run.error = Some(format!("部分成功：{total_ok}/{} 页完成", total_ok + rem_fail));
        }
    }

    run.status = "completed".into();
    run.usage.tool_calls_used += 1;
    run.usage.cost_usd += img.estimated_cost_usd;
    run.updated_at = Utc::now();
    if let Err(e) = st.pg.upsert_run(&run).await {
        return (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": e.to_string() }))).into_response();
    }

    let _ = st
        .pg
        .append_audit_chain(
            run.tenant_id,
            "editor_user",
            "studio_slot_filled",
            run.id,
            serde_json::json!({ "slot_index": body.index, "new_image_id": new_image_id, "bytes": img.bytes.len() }),
        )
        .await;

    (
        StatusCode::OK,
        Json(serde_json::json!({
            "ok": true,
            "run_id": run.id,
            "slot_index": body.index,
            "new_image_id": new_image_id,
            "preview_url": format!("/api/v1/runs/{run_id}/studio-images/{new_image_id}")
        })),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_image_insert_instructions_accurately() {
        assert!(is_image_insert_instruction("增加一个配图"));
        assert!(is_image_insert_instruction("在这里插张示意图"));
        assert!(is_image_insert_instruction("帮我画个架构图"));
        assert!(!is_image_insert_instruction("改得更口语锐利一点"));
        assert!(!is_image_insert_instruction("把这段精简成两句话"));
        assert!(!is_image_insert_instruction("删掉配图"));
    }
}
