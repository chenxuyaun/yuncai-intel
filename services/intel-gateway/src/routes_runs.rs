use crate::state::{
    ApprovalDto, CoverDto, CreateRunDto, DeriveDto, ForkDto, GatewayState, HealthDto,
    IllustrationDto, ReviseDto, UpdateArticleDto,
};
use crate::{manifest, redaction};
use axum::{
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{
        sse::{Event, KeepAlive, Sse},
        IntoResponse, Json,
    },
};
use chrono::Utc;
use contracts_proto::intel::v1::{
    orchestrator_service_client::OrchestratorServiceClient, BudgetPolicy as ProtoBudget,
    ForkFromBundleRequest, GetWorkflowRequest, HumanApprovalRequest, StartWorkflowRequest,
    StreamRunEventsRequest,
};
use domain_core::{
    audit_article_citations, insert_markdown_image_after_section, parse_verify_report,
    parse_workflow_kind, AgentCheckpoint, ArticleDraft,
    WORKFLOW_KIND_IMAGE_BATCH, WORKFLOW_KIND_INTEL_ARTICLE, WORKFLOW_KIND_XHS_CARD,
};
use ports::{ImageGenPort, ImageGenRequest, KnowledgeStorePort, LlmPort, LlmRequest, ModelRole};
use shared_kernel::{default_tenant_id, sha256_hex};
use std::convert::Infallible;
use std::time::Duration;
use tokio_stream::{Stream, StreamExt};
use utoipa::OpenApi;
use uuid::Uuid;

#[derive(OpenApi)]
#[openapi(
    info(title = "Yuncai Intel Distributed OpenAPI", version = "2.0.0"),
    paths(health, command_overview, architecture_manifest, preview_snapshot, derive_platform, generate_cover, start_run, get_run, get_run_trace, fork_run, update_article, decide_approval),
    components(schemas(HealthDto, CreateRunDto, DeriveDto, CoverDto, ApprovalDto, ForkDto, UpdateArticleDto, crate::state::AssistantChatDto, crate::state::AssistantMsgDto))
)]
pub struct ApiDoc;

#[utoipa::path(post, path = "/api/v1/runs/{run_id}/derive", request_body = DeriveDto, responses((status = 200)))]
pub async fn derive_platform(
    State(st): State<GatewayState>,
    Path(run_id): Path<Uuid>,
    Json(body): Json<DeriveDto>,
) -> impl IntoResponse {
    if !st.router.has_ready_provider(ModelRole::Assist).await {
        return (StatusCode::SERVICE_UNAVAILABLE, Json(serde_json::json!({ "error": "未配置可用对话供应商或 API Key" }))).into_response();
    }
    let run = match st.pg.get_run(run_id).await {
        Ok(Some(r)) => r,
        Ok(None) => return (StatusCode::NOT_FOUND, Json(serde_json::json!({ "error": "任务不存在" }))).into_response(),
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": e.to_string() }))).into_response(),
    };
    let Some(article) = &run.article else {
        return (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "error": "任务尚未生成文章，无法派生" }))).into_response();
    };

    let valid_codes: std::collections::HashSet<String> = run
        .evidence_bundle
        .as_ref()
        .map(|b| b.items.iter().map(|i| i.ref_code.clone()).collect())
        .unwrap_or_default();

    let policy = st.router.policy().await;
    let platform = body.platform.trim().to_lowercase();
    let (sys_prefix, platform_label, compliance_mode) = match platform.as_str() {
        "xiaohongshu" => (
            policy.derive_xhs_prompt.as_str(),
            "小红书图文",
            "manual-copy",
        ),
        "x_thread" => (
            policy.derive_x_prompt.as_str(),
            "X 线程",
            "manual-clipboard",
        ),
        _ => return (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "error": "platform 仅支持 xiaohongshu 或 x_thread" }))).into_response(),
    };

    let tone_note = body.tone.as_deref().filter(|s| !s.trim().is_empty()).unwrap_or("克制专业、有信息密度");
    let user_prompt = format!(
        "派生平台：{platform_label}\n语气：{tone_note}\n允许引用编号：{:?}\n\n【原文章】\n{}",
        valid_codes, article.markdown
    );

    let llm_resp = match st
        .router
        .complete(LlmRequest {
            role: ModelRole::Assist,
            static_system_prefix: sys_prefix.into(),
            user_prompt,
            temperature: policy.derive_temperature,
            json_mode: true,
            prefer_pro: false,
        })
        .await
    {
        Ok(r) => r,
        Err(e) => return (StatusCode::BAD_GATEWAY, Json(serde_json::json!({ "error": e.to_string() }))).into_response(),
    };

    let mut derived: serde_json::Value = match serde_json::from_str(&llm_resp.content) {
        Ok(v) => v,
        Err(e) => return (StatusCode::BAD_GATEWAY, Json(serde_json::json!({ "error": format!("派生 JSON 解析失败：{e}") }))).into_response(),
    };

    let raw_refs: Vec<String> = derived
        .get("cited_refs")
        .and_then(|v| v.as_array())
        .map(|arr| arr.iter().filter_map(|x| x.as_str().map(String::from)).collect())
        .unwrap_or_default();
    let kept_refs: Vec<String> = raw_refs.iter().filter(|c| valid_codes.contains(*c)).cloned().collect();
    let dropped_refs: Vec<String> = raw_refs.iter().filter(|c| !valid_codes.contains(*c)).cloned().collect();

    if let Some(obj) = derived.as_object_mut() {
        obj.insert("platform".into(), serde_json::json!(platform));
        obj.insert("compliance_mode".into(), serde_json::json!(compliance_mode));
        obj.insert("valid_refs".into(), serde_json::json!(kept_refs));
        obj.insert("dropped_refs".into(), serde_json::json!(dropped_refs));
        obj.insert("cost_usd".into(), serde_json::json!(llm_resp.cost_usd));
        obj.insert("source_article_sha256".into(), serde_json::json!(article.article_sha256));
    }

    let _ = st
        .pg
        .append_audit_chain(
            run.tenant_id,
            "editor_assistant",
            "platform_derived",
            article.id,
            serde_json::json!({ "platform": platform, "compliance_mode": compliance_mode, "valid_refs": kept_refs }),
        )
        .await;

    (StatusCode::OK, Json(derived)).into_response()
}

#[utoipa::path(post, path = "/api/v1/runs/{run_id}/cover", request_body = CoverDto, responses((status = 200)))]
pub async fn generate_cover(
    State(st): State<GatewayState>,
    Path(run_id): Path<Uuid>,
    Json(body): Json<CoverDto>,
) -> impl IntoResponse {
    if !st.router.has_ready_provider(ModelRole::Image).await {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({
                "error": "未配置可用生图服务：请在模型中心配置默认生图通道与 API Key（不伪造假封面）",
                "required_env": ["MUSE2API_BASE_URL", "MUSE2API_API_KEY"]
            })),
        )
            .into_response();
    }
    let Some(seaweed) = &st.seaweed else {
        return (StatusCode::SERVICE_UNAVAILABLE, Json(serde_json::json!({ "error": "未配置 SEAWEEDFS_S3_URL" }))).into_response();
    };
    let run = match st.pg.get_run(run_id).await {
        Ok(Some(r)) => r,
        Ok(None) => return (StatusCode::NOT_FOUND, Json(serde_json::json!({ "error": "任务不存在" }))).into_response(),
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": e.to_string() }))).into_response(),
    };
    let prompt = body
        .prompt
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .unwrap_or_else(|| {
            let t = run.article.as_ref().map(|a| a.title.as_str()).unwrap_or(&run.objective);
            format!("极简瑞士工程美学插画封面，无任何文字，主题：{t}，浅灰白与靛蓝青绿点缀，留白克制，专业出版质感")
        });
    let size = body.size.as_deref().unwrap_or("1280x544");
    let img = match st
        .router
        .generate(ImageGenRequest {
            prompt,
            size: size.to_string(),
            style_hint: None,
        })
        .await
    {
        Ok(res) => res,
        Err(e) => return (StatusCode::BAD_GATEWAY, Json(serde_json::json!({ "error": e.to_string() }))).into_response(),
    };
    let img_bytes = img.bytes;
    let detected_ct = detect_image_content_type(&img_bytes);
    // Canonical extension-less S3 key avoids stale .png vs .webp collisions; `get_cover` still falls back to legacy `.png`.
    let key = format!("{}/covers/{run_id}", run.tenant_id);
    let s3_uri = match seaweed.put_raw_object(&key, detected_ct, &img_bytes).await {
        Ok(u) => u,
        Err(e) => return (StatusCode::BAD_GATEWAY, Json(serde_json::json!({ "error": e.to_string() }))).into_response(),
    };
    let _ = st
        .pg
        .append_audit_chain(
            run.tenant_id,
            &img.provider_id,
            "cover_generated",
            run.article.as_ref().map(|a| a.id).unwrap_or(run.id),
            serde_json::json!({
                "s3_uri": s3_uri,
                "content_type": detected_ct,
                "bytes": img_bytes.len(),
                "size": size,
                "provider_id": img.provider_id,
                "model": img.model,
                "latency_ms": img.latency_ms,
                "pricing_unknown": img.pricing_unknown,
            }),
        )
        .await;
    (
        StatusCode::OK,
        Json(serde_json::json!({
            "ok": true,
            "run_id": run_id,
            "s3_uri": s3_uri,
            "content_type": detected_ct,
            "bytes": img_bytes.len(),
            "provider_id": img.provider_id,
            "model": img.model,
            "latency_ms": img.latency_ms,
            "preview_url": format!("/api/v1/runs/{run_id}/cover")
        })),
    )
        .into_response()
}

fn detect_image_content_type(bytes: &[u8]) -> &'static str {
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        "image/jpeg"
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        "image/webp"
    } else {
        "image/png"
    }
}

pub async fn get_cover(State(st): State<GatewayState>, Path(run_id): Path<Uuid>) -> impl IntoResponse {
    let Some(seaweed) = &st.seaweed else {
        return (StatusCode::SERVICE_UNAVAILABLE, "seaweedfs not configured").into_response();
    };
    let canonical_key = format!("{}/covers/{run_id}", default_tenant_id());
    let legacy_key = format!("{}/covers/{run_id}.png", default_tenant_id());
    let loaded = match seaweed.get_raw_object(&canonical_key).await {
        Ok(b) if !b.is_empty() => Ok(b),
        _ => seaweed.get_raw_object(&legacy_key).await,
    };
    match loaded {
        Ok(bytes) => {
            let ct = detect_image_content_type(&bytes);
            (
                StatusCode::OK,
                [(axum::http::header::CONTENT_TYPE, ct)],
                bytes,
            )
                .into_response()
        }
        Err(_) => (StatusCode::NOT_FOUND, "cover not generated").into_response(),
    }
}

/// Generates an inline article illustration via `ImageGenPort`, stores it in SeaweedFS with real MIME,
/// and optionally appends `![alt](http://.../illustrations/{id})` into the article Markdown so WeChat
/// draft push automatically uploads it to `/cgi-bin/media/uploadimg` (with WebP->PNG transcoding).
pub async fn generate_illustration(
    State(st): State<GatewayState>,
    Path(run_id): Path<Uuid>,
    Json(body): Json<IllustrationDto>,
) -> impl IntoResponse {
    if !st.router.has_ready_provider(ModelRole::Image).await {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({ "error": "未配置可用生图服务（image 角色）" })),
        )
            .into_response();
    }
    let Some(seaweed) = &st.seaweed else {
        return (StatusCode::SERVICE_UNAVAILABLE, Json(serde_json::json!({ "error": "未配置 SEAWEEDFS_S3_URL" }))).into_response();
    };
    let mut run = match st.pg.get_run(run_id).await {
        Ok(Some(r)) => r,
        Ok(None) => return (StatusCode::NOT_FOUND, Json(serde_json::json!({ "error": "任务不存在" }))).into_response(),
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": e.to_string() }))).into_response(),
    };
    let title = run.article.as_ref().map(|a| a.title.as_str()).unwrap_or(&run.objective).to_string();
    let prompt = body
        .prompt
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .unwrap_or_else(|| {
            format!("极简扁平概念配图，无任何文字与水印，解释主题「{title}」，清爽白底与蓝色/青色线条，专业技术专栏质感")
        });
    let alt = body
        .alt
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("正文配图")
        .to_string();
    let size = body.size.as_deref().unwrap_or("1024x576");

    let img = match st
        .router
        .generate(ImageGenRequest {
            prompt,
            size: size.to_string(),
            style_hint: None,
        })
        .await
    {
        Ok(res) => res,
        Err(e) => return (StatusCode::BAD_GATEWAY, Json(serde_json::json!({ "error": e.to_string() }))).into_response(),
    };
    let detected_ct = detect_image_content_type(&img.bytes);
    let image_id = Uuid::now_v7();
    let key = format!("{}/illustrations/{run_id}/{image_id}", run.tenant_id);
    let s3_uri = match seaweed.put_raw_object(&key, detected_ct, &img.bytes).await {
        Ok(u) => u,
        Err(e) => return (StatusCode::BAD_GATEWAY, Json(serde_json::json!({ "error": e.to_string() }))).into_response(),
    };

    let preview_path = format!("/api/v1/runs/{run_id}/illustrations/{image_id}");
    let policy = st.router.policy().await;
    let base_url = policy.public_base_url.unwrap_or_else(|| {
        let bind_addr = std::env::var("GATEWAY_BIND_ADDR").unwrap_or_else(|_| "127.0.0.1:8088".into());
        format!("http://{bind_addr}")
    });
    let local_url = format!("{base_url}{preview_path}");

    let mut appended = false;
    let mut new_sha256: Option<String> = None;
    if body.append_to_article.unwrap_or(true)
        && let Some(prev_art) = run.article.clone()
    {
        let _ = st
            .pg
            .push_article_revision(
                run.tenant_id,
                run.id,
                &prev_art.title,
                &prev_art.markdown,
                &prev_art.article_sha256,
                "插入正文配图",
            )
            .await;
    }
    if body.append_to_article.unwrap_or(true)
        && let Some(article) = run.article.as_mut()
    {
        let md_img = format!("![{alt}]({local_url})");
        article.markdown = insert_markdown_image_after_section(
            &article.markdown,
            body.insert_after_section,
            &md_img,
        );
        article.article_sha256 = sha256_hex(article.markdown.as_bytes());
        article.created_at = Utc::now();
        new_sha256 = Some(article.article_sha256.clone());
        run.status = "awaiting_human_approval".into();
        run.updated_at = Utc::now();
        if let Err(e) = st.pg.upsert_run(&run).await {
            return (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": e.to_string() }))).into_response();
        }
        appended = true;
    }

    let _ = st
        .pg
        .append_audit_chain(
            run.tenant_id,
            &img.provider_id,
            "illustration_generated",
            run.article.as_ref().map(|a| a.id).unwrap_or(run.id),
            serde_json::json!({
                "image_id": image_id,
                "s3_uri": s3_uri,
                "content_type": detected_ct,
                "bytes": img.bytes.len(),
                "appended_to_article": appended,
                "insert_after_section": body.insert_after_section,
                "provider_id": img.provider_id,
                "model": img.model,
            }),
        )
        .await;

    (
        StatusCode::OK,
        Json(serde_json::json!({
            "ok": true,
            "image_id": image_id,
            "s3_uri": s3_uri,
            "content_type": detected_ct,
            "bytes": img.bytes.len(),
            "preview_url": preview_path,
            "markdown_snippet": format!("![{alt}]({local_url})"),
            "appended_to_article": appended,
            "new_article_sha256": new_sha256,
            "provider_id": img.provider_id,
            "model": img.model,
            "latency_ms": img.latency_ms,
        })),
    )
        .into_response()
}

pub async fn get_illustration(
    State(st): State<GatewayState>,
    Path((run_id, image_id)): Path<(Uuid, Uuid)>,
) -> impl IntoResponse {
    let Some(seaweed) = &st.seaweed else {
        return (StatusCode::SERVICE_UNAVAILABLE, "seaweedfs not configured").into_response();
    };
    let key = format!("{}/illustrations/{run_id}/{image_id}", default_tenant_id());
    match seaweed.get_raw_object(&key).await {
        Ok(bytes) => {
            let ct = detect_image_content_type(&bytes);
            (
                StatusCode::OK,
                [(axum::http::header::CONTENT_TYPE, ct)],
                bytes,
            )
                .into_response()
        }
        Err(_) => (StatusCode::NOT_FOUND, "illustration not found").into_response(),
    }
}

#[utoipa::path(get, path = "/api/v1/snapshots/{snapshot_id}/preview", responses((status = 200)))]
pub async fn preview_snapshot(State(st): State<GatewayState>, Path(snapshot_id): Path<Uuid>) -> impl IntoResponse {
    let Some(seaweed) = &st.seaweed else {
        return (StatusCode::SERVICE_UNAVAILABLE, Json(serde_json::json!({ "error": "未配置 SEAWEEDFS_S3_URL" }))).into_response();
    };
    let Some((canonical_url, s3_uri, sha256, tier)) = st
        .pg
        .get_snapshot_uri(default_tenant_id(), snapshot_id)
        .await
        .ok()
        .flatten()
    else {
        return (StatusCode::NOT_FOUND, Json(serde_json::json!({ "error": "快照不存在" }))).into_response();
    };

    const MAX_PREVIEW_BYTES: usize = 256 * 1024;
    match seaweed.get_zstd_bounded(&s3_uri, MAX_PREVIEW_BYTES).await {
        Ok((bytes, truncated)) => {
            let mut body_val = serde_json::json!({
                "snapshot_id": snapshot_id,
                "canonical_url": canonical_url,
                "s3_bronze_uri": s3_uri,
                "content_sha256": sha256,
                "authority_tier": tier,
                "truncated": truncated,
                "byte_len": bytes.len(),
                "text": String::from_utf8_lossy(&bytes).chars().take(12_000).collect::<String>(),
            });
            let redaction = redaction::redact_json_value(&mut body_val);
            if let Some(obj) = body_val.as_object_mut() {
                obj.insert("redaction_summary".into(), serde_json::to_value(redaction).unwrap_or_default());
            }
            (StatusCode::OK, Json(body_val)).into_response()
        }
        Err(e) => (StatusCode::BAD_GATEWAY, Json(serde_json::json!({ "error": e.to_string() }))).into_response(),
    }
}

#[utoipa::path(get, path = "/api/v1/architecture/manifest", responses((status = 200)))]
pub async fn architecture_manifest() -> impl IntoResponse {
    (StatusCode::OK, Json(manifest::build_live_manifest())).into_response()
}

#[utoipa::path(get, path = "/api/v1/health", responses((status = 200, body = HealthDto)))]
pub async fn health(State(st): State<GatewayState>) -> Json<HealthDto> {
    let ds_ok = st.router.has_ready_provider(ModelRole::Assist).await;
    let muse_ok = st.router.has_ready_provider(ModelRole::Image).await;
    Json(HealthDto {
        ok: true,
        service: "intel-gateway".into(),
        postgres_connected: true,
        clickhouse_enabled: st.ch.is_some(),
        deepseek_configured: ds_ok,
        muse2api_configured: muse_ok,
        freepublish_blocked: true,
    })
}

pub async fn openapi_json() -> Json<utoipa::openapi::OpenApi> {
    Json(ApiDoc::openapi())
}

#[utoipa::path(get, path = "/api/v1/command/overview", responses((status = 200)))]
pub async fn command_overview(State(st): State<GatewayState>) -> impl IntoResponse {
    match st.pg.fetch_full_dashboard_overview(default_tenant_id()).await {
        Ok(val) => (StatusCode::OK, Json(val)).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": e.to_string() }))).into_response(),
    }
}

pub async fn get_studio_image(
    State(st): State<GatewayState>,
    Path((run_id, image_id)): Path<(Uuid, Uuid)>,
) -> impl IntoResponse {
    let Some(seaweed) = &st.seaweed else {
        return (StatusCode::SERVICE_UNAVAILABLE, "seaweedfs not configured").into_response();
    };
    let key = format!("{}/studio/{run_id}/{image_id}", default_tenant_id());
    match seaweed.get_raw_object(&key).await {
        Ok(bytes) => {
            let ct = detect_image_content_type(&bytes);
            (
                StatusCode::OK,
                [(axum::http::header::CONTENT_TYPE, ct)],
                bytes,
            )
                .into_response()
        }
        Err(_) => (StatusCode::NOT_FOUND, "studio image not found").into_response(),
    }
}

pub async fn list_workflows(State(st): State<GatewayState>) -> impl IntoResponse {
    let assist_ready = st.router.has_ready_provider(ModelRole::Assist).await;
    let draft_ready = st.router.has_ready_provider(ModelRole::Draft).await;
    let image_ready = st.router.has_ready_provider(ModelRole::Image).await;
    let seaweed_ready = st.seaweed.is_some();
    (
        StatusCode::OK,
        Json(serde_json::json!({
            "workflows": [
                {
                    "kind": WORKFLOW_KIND_INTEL_ARTICLE,
                    "label": "情报文章",
                    "description": "检索采集 → 原文核验 → 冻结证据包 → 流式成稿 → 审校 → Ed25519 签发 → 微信草稿箱",
                    "ready": draft_ready,
                    "requires": ["draft", "extract"]
                },
                {
                    "kind": WORKFLOW_KIND_IMAGE_BATCH,
                    "label": "独立生图",
                    "description": "提示词扩写（Assist）→ 批量生图（ImageGenPort）→ SeaweedFS 归档与画廊预览",
                    "ready": image_ready && seaweed_ready,
                    "expand_ready": assist_ready,
                    "requires": ["image", "seaweedfs"]
                },
                {
                    "kind": WORKFLOW_KIND_XHS_CARD,
                    "label": "小红书套图",
                    "description": "文案与分镜策划（Assist）→ 竖版 3:4 套图渲染（ImageGenPort）→ 归档画廊与一键复制",
                    "ready": assist_ready && image_ready && seaweed_ready,
                    "requires": ["assist", "image", "seaweedfs"]
                }
            ]
        })),
    )
        .into_response()
}

#[utoipa::path(post, path = "/api/v1/runs", request_body = CreateRunDto, responses((status = 202)))]
pub async fn start_run(State(st): State<GatewayState>, Json(body): Json<CreateRunDto>) -> impl IntoResponse {
    let title = body.title.trim().to_string();
    if title.is_empty() {
        return (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "error": "选题标题或画面主题不能为空" }))).into_response();
    }
    let workflow_kind = match parse_workflow_kind(body.workflow_kind.as_deref().unwrap_or(WORKFLOW_KIND_INTEL_ARTICLE)) {
        Ok(k) => k,
        Err(e) => return (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "error": e }))).into_response(),
    };
    let input_json = body
        .input
        .map(|v| serde_json::to_string(&v).unwrap_or_default())
        .unwrap_or_default();
    let mut client = match OrchestratorServiceClient::connect(st.orchestrator_grpc_url.clone()).await {
        Ok(c) => c,
        Err(e) => return (StatusCode::BAD_GATEWAY, Json(serde_json::json!({ "error": format!("连接 orchestrator gRPC 失败：{e}") }))).into_response(),
    };
    let policy = st.router.policy().await;
    let cap = policy.max_sources_limit.clamp(1, 20);
    let max_sources = body.max_sources.unwrap_or(policy.default_max_sources).clamp(1, cap);
    let resp = client
        .start_workflow(StartWorkflowRequest {
            tenant_id: default_tenant_id().to_string(),
            topic_title: title.clone(),
            query: body.query.filter(|s| !s.trim().is_empty()).unwrap_or_else(|| title.clone()),
            objective: body.objective.filter(|s| !s.trim().is_empty()).unwrap_or_else(|| title.clone()),
            max_sources,
            budget: Some(ProtoBudget {
                max_turns: policy.default_budget_max_turns,
                max_tool_calls: policy.default_budget_max_tool_calls,
                max_total_tokens: policy.default_budget_max_tokens,
                max_cost_usd: policy.default_budget_max_cost_usd,
            }),
            idempotency_key: Uuid::now_v7().to_string(),
            traceparent: obs_telemetry::new_traceparent(),
            workflow_kind: workflow_kind.into(),
            input_json,
        })
        .await;
    match resp {
        Ok(r) => {
            let inner = r.into_inner();
            (StatusCode::ACCEPTED, Json(serde_json::json!({
                "run_id": inner.run_id,
                "topic_id": inner.topic_id,
                "workflow_kind": workflow_kind,
                "status": inner.status
            }))).into_response()
        }
        Err(e) => (StatusCode::BAD_GATEWAY, Json(serde_json::json!({ "error": e.message() }))).into_response(),
    }
}

#[utoipa::path(get, path = "/api/v1/runs/{run_id}", responses((status = 200)))]
pub async fn get_run(State(st): State<GatewayState>, Path(run_id): Path<Uuid>) -> impl IntoResponse {
    let mut client = match OrchestratorServiceClient::connect(st.orchestrator_grpc_url.clone()).await {
        Ok(c) => c,
        Err(e) => return (StatusCode::BAD_GATEWAY, Json(serde_json::json!({ "error": e.to_string() }))).into_response(),
    };
    match client
        .get_workflow(GetWorkflowRequest {
            tenant_id: default_tenant_id().to_string(),
            run_id: run_id.to_string(),
        })
        .await
    {
        Ok(r) => {
            let parsed: serde_json::Value = serde_json::from_str(&r.into_inner().run_json).unwrap_or_default();
            (StatusCode::OK, Json(parsed)).into_response()
        }
        Err(e) => (StatusCode::NOT_FOUND, Json(serde_json::json!({ "error": e.message() }))).into_response(),
    }
}

#[utoipa::path(get, path = "/api/v1/runs/{run_id}/trace", responses((status = 200)))]
pub async fn get_run_trace(State(st): State<GatewayState>, Path(run_id): Path<Uuid>) -> impl IntoResponse {
    let mut trace = match st.pg.fetch_run_trace(default_tenant_id(), run_id).await {
        Ok(Some(v)) => v,
        Ok(None) => return (StatusCode::NOT_FOUND, Json(serde_json::json!({ "error": "任务不存在" }))).into_response(),
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": e.to_string() }))).into_response(),
    };

    let nats_url = format!("{}/jsz?streams=true&consumers=true", st.nats_monitor_url.trim_end_matches('/'));
    let nats_info = match st.http.get(&nats_url).timeout(Duration::from_millis(1500)).send().await {
        Ok(resp) if resp.status().is_success() => match resp.json::<serde_json::Value>().await {
            Ok(raw) => {
                let mut streams = Vec::new();
                if let Some(arr) = raw.pointer("/account_details/0/stream_detail").and_then(|v| v.as_array()) {
                    for s in arr {
                        let consumers: Vec<serde_json::Value> = s
                            .get("consumer_detail")
                            .and_then(|v| v.as_array())
                            .map(|cs| {
                                cs.iter()
                                    .map(|c| serde_json::json!({
                                        "name": c["name"],
                                        "delivered": c.pointer("/delivered/stream_seq"),
                                        "ack_floor": c.pointer("/ack_floor/stream_seq"),
                                        "num_ack_pending": c["num_ack_pending"],
                                        "num_redelivered": c["num_redelivered"],
                                        "num_pending": c["num_pending"],
                                    }))
                                    .collect()
                            })
                            .unwrap_or_default();
                        streams.push(serde_json::json!({
                            "name": s["name"],
                            "messages": s.pointer("/state/messages"),
                            "bytes": s.pointer("/state/bytes"),
                            "consumers": consumers,
                        }));
                    }
                }
                serde_json::json!({
                    "available": true,
                    "streams": streams,
                    "total_messages": raw["messages"],
                    "total_bytes": raw["bytes"],
                })
            }
            Err(e) => serde_json::json!({ "available": false, "error": e.to_string() }),
        },
        Ok(resp) => serde_json::json!({ "available": false, "error": format!("HTTP {}", resp.status()) }),
        Err(e) => serde_json::json!({ "available": false, "error": e.to_string() }),
    };

    if let Some(obj) = trace.as_object_mut() {
        let mut total_masked = 0usize;
        let mut cats = std::collections::BTreeSet::new();
        if let Some(arr) = obj.get_mut("outbox_events").and_then(|v| v.as_array_mut()) {
            for item in arr.iter_mut() {
                if let Some(payload) = item.get_mut("payload") {
                    let s = redaction::redact_json_value(payload);
                    total_masked += s.masked_count;
                    cats.extend(s.categories);
                }
            }
        }
        if let Some(arr) = obj.get_mut("audits").and_then(|v| v.as_array_mut()) {
            for item in arr.iter_mut() {
                if let Some(payload) = item.get_mut("payload") {
                    let s = redaction::redact_json_value(payload);
                    total_masked += s.masked_count;
                    cats.extend(s.categories);
                }
            }
        }
        obj.insert(
            "redaction_summary".into(),
            serde_json::json!({
                "masked_count": total_masked,
                "categories": cats.into_iter().collect::<Vec<_>>(),
                "mode": "server_side_regex_and_key_filter",
            }),
        );
        obj.insert("nats".into(), nats_info);
        let ds_ok = st.router.has_ready_provider(ModelRole::Assist).await;
        let muse_ok = st.router.has_ready_provider(ModelRole::Image).await;
        obj.insert(
            "gateway".into(),
            serde_json::json!({
                "service": "intel-gateway",
                "postgres_connected": true,
                "clickhouse_enabled": st.ch.is_some(),
                "deepseek_configured": ds_ok,
                "muse2api_configured": muse_ok,
                "freepublish_blocked": true,
                "orchestrator_grpc_url": st.orchestrator_grpc_url,
            }),
        );
    }
    (StatusCode::OK, Json(trace)).into_response()
}

#[utoipa::path(post, path = "/api/v1/runs/{run_id}/fork", request_body = ForkDto, responses((status = 202)))]
pub async fn fork_run(State(st): State<GatewayState>, Path(run_id): Path<Uuid>, Json(body): Json<ForkDto>) -> impl IntoResponse {
    let mut client = match OrchestratorServiceClient::connect(st.orchestrator_grpc_url.clone()).await {
        Ok(c) => c,
        Err(e) => return (StatusCode::BAD_GATEWAY, Json(serde_json::json!({ "error": e.to_string() }))).into_response(),
    };
    match client
        .fork_from_bundle(ForkFromBundleRequest {
            tenant_id: default_tenant_id().to_string(),
            source_run_id: run_id.to_string(),
            editorial_feedback: body.editorial_feedback,
        })
        .await
    {
        Ok(r) => {
            let i = r.into_inner();
            (StatusCode::ACCEPTED, Json(serde_json::json!({
                "run_id": i.run_id,
                "topic_id": i.topic_id,
                "status": i.status
            }))).into_response()
        }
        Err(e) => (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "error": e.message() }))).into_response(),
    }
}

/// Retries an `interrupted` or `failed` run honestly without mutating audit history:
/// - if a frozen evidence bundle exists, resumes at drafting via `fork_from_bundle` (zero re-collection cost);
pub fn is_active_run_status(status: &str) -> bool {
    matches!(
        status,
        "planned"
            | "collecting"
            | "decomposing"
            | "freezing"
            | "drafting"
            | "expanding_prompt"
            | "planning_cards"
            | "generating_images"
    )
}

/// Cooperatively cancels an in-flight workflow run via Core NATS (`SUBJECT_RUN_CANCEL`),
/// immediately preserving any completed draft/evidence/images.
pub async fn cancel_run(State(st): State<GatewayState>, Path(run_id): Path<Uuid>) -> impl IntoResponse {
    let mut run = match st.pg.get_run(run_id).await {
        Ok(Some(r)) => r,
        Ok(None) => return (StatusCode::NOT_FOUND, Json(serde_json::json!({ "error": "任务不存在" }))).into_response(),
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": e.to_string() }))).into_response(),
    };
    if !is_active_run_status(&run.status) {
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({ "error": "当前任务已结束，无需停止" })),
        )
            .into_response();
    }

    if let Some(nats) = &st.nats {
        let _ = nats
            .publish_core_json(
                infra_nats::SUBJECT_RUN_CANCEL,
                &serde_json::json!({ "run_id": run.id.to_string(), "reason": "user_requested" }),
            )
            .await;
    }

    let preserved_article = run.article.is_some();
    let img_count = run
        .artifact_json
        .as_ref()
        .and_then(|v| v.get("images"))
        .and_then(|v| v.as_array())
        .map(|a| a.len())
        .unwrap_or(0);
    if preserved_article {
        run.status = "awaiting_human_approval".into();
        run.error = None;
    } else {
        run.status = "interrupted".into();
        run.error = Some(if img_count > 0 {
            format!("已按你的要求停止（已保留已生成的 {img_count} 张图片）")
        } else if run.evidence_bundle.is_some() {
            "已按你的要求停止（已保留收集到的参考资料，点「再试一次」可直接续写）".into()
        } else {
            "已按你的要求停止（可以随时点「再试一次」或换个要求重来）".into()
        });
    }
    run.updated_at = Utc::now();
    if let Err(e) = st.pg.upsert_run(&run).await {
        return (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": e.to_string() }))).into_response();
    }
    let _ = st
        .pg
        .append_audit_chain(
            run.tenant_id,
            "user",
            "run_cancel_requested",
            run.id,
            serde_json::json!({
                "final_status": run.status,
                "preserved_article": preserved_article,
                "preserved_images": img_count,
            }),
        )
        .await;

    (
        StatusCode::OK,
        Json(serde_json::json!({
            "ok": true,
            "run_id": run.id,
            "status": run.status,
            "preserved_article": preserved_article,
            "preserved_images": img_count,
            "message": if preserved_article {
                "已停止后续优化，已保留当前初稿"
            } else {
                "已停止当前任务，前面完成的进度已保留"
            }
        })),
    )
        .into_response()
}

/// - otherwise restarts collection via `start_workflow` using the original topic title/query/budget.
pub async fn retry_run(State(st): State<GatewayState>, Path(run_id): Path<Uuid>) -> impl IntoResponse {
    let run = match st.pg.get_run(run_id).await {
        Ok(Some(r)) => r,
        Ok(None) => return (StatusCode::NOT_FOUND, Json(serde_json::json!({ "error": "任务不存在" }))).into_response(),
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": e.to_string() }))).into_response(),
    };
    if !matches!(run.status.as_str(), "interrupted" | "failed") {
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "error": format!("仅支持重试已中断（interrupted）或失败（failed）的任务，当前状态：{}", run.status)
            })),
        )
            .into_response();
    }

    let mut client = match OrchestratorServiceClient::connect(st.orchestrator_grpc_url.clone()).await {
        Ok(c) => c,
        Err(e) => return (StatusCode::BAD_GATEWAY, Json(serde_json::json!({ "error": format!("连接 orchestrator gRPC 失败：{e}") }))).into_response(),
    };

    if run.evidence_bundle.is_some() {
        match client
            .fork_from_bundle(ForkFromBundleRequest {
                tenant_id: run.tenant_id.to_string(),
                source_run_id: run.id.to_string(),
                editorial_feedback: "断点恢复重试（复用已冻结证据包）".into(),
            })
            .await
        {
            Ok(r) => {
                let i = r.into_inner();
                let _ = st
                    .pg
                    .append_audit_chain(
                        run.tenant_id,
                        "intel-gateway",
                        "run_retry_triggered",
                        run.id,
                        serde_json::json!({ "new_run_id": i.run_id, "mode": "resumed_from_bundle" }),
                    )
                    .await;
                (
                    StatusCode::ACCEPTED,
                    Json(serde_json::json!({
                        "run_id": i.run_id,
                        "topic_id": i.topic_id,
                        "status": i.status,
                        "mode": "resumed_from_bundle"
                    })),
                )
                    .into_response()
            }
            Err(e) => (StatusCode::BAD_GATEWAY, Json(serde_json::json!({ "error": e.message() }))).into_response(),
        }
    } else {
        let (title, query) = match st.pg.get_topic_by_id(run.topic_id).await {
            Ok(Some(t)) => t,
            Ok(None) => (run.objective.clone(), run.objective.clone()),
            Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": e.to_string() }))).into_response(),
        };
        match client
            .start_workflow(StartWorkflowRequest {
                tenant_id: run.tenant_id.to_string(),
                topic_title: title,
                query,
                objective: run.objective.clone(),
                max_sources: 5,
                budget: Some(ProtoBudget {
                    max_turns: run.budget.max_turns,
                    max_tool_calls: run.budget.max_tool_calls,
                    max_total_tokens: run.budget.max_total_tokens,
                    max_cost_usd: run.budget.max_cost_usd,
                }),
                idempotency_key: Uuid::now_v7().to_string(),
                traceparent: obs_telemetry::new_traceparent(),
                workflow_kind: run.workflow_kind.clone(),
                input_json: run
                    .input_json
                    .as_ref()
                    .map(|v| serde_json::to_string(v).unwrap_or_default())
                    .unwrap_or_default(),
            })
            .await
        {
            Ok(r) => {
                let i = r.into_inner();
                let _ = st
                    .pg
                    .append_audit_chain(
                        run.tenant_id,
                        "intel-gateway",
                        "run_retry_triggered",
                        run.id,
                        serde_json::json!({ "new_run_id": i.run_id, "mode": "restarted_collection" }),
                    )
                    .await;
                (
                    StatusCode::ACCEPTED,
                    Json(serde_json::json!({
                        "run_id": i.run_id,
                        "topic_id": i.topic_id,
                        "status": i.status,
                        "mode": "restarted_collection"
                    })),
                )
                    .into_response()
            }
            Err(e) => (StatusCode::BAD_GATEWAY, Json(serde_json::json!({ "error": e.message() }))).into_response(),
        }
    }
}

#[utoipa::path(put, path = "/api/v1/runs/{run_id}/article", request_body = UpdateArticleDto, responses((status = 200)))]
pub async fn update_article(
    State(st): State<GatewayState>,
    Path(run_id): Path<Uuid>,
    Json(body): Json<UpdateArticleDto>,
) -> impl IntoResponse {
    let clean_md = body.markdown.trim().to_string();
    if clean_md.is_empty() {
        return (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "error": "正文不能为空" }))).into_response();
    }
    let mut run = match st.pg.get_run(run_id).await {
        Ok(Some(r)) => r,
        Ok(None) => return (StatusCode::NOT_FOUND, Json(serde_json::json!({ "error": "任务不存在" }))).into_response(),
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": e.to_string() }))).into_response(),
    };

    let title = body
        .title
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            clean_md
                .lines()
                .find(|l| !l.trim().is_empty())
                .map(|l| l.trim_start_matches('#').trim().to_string())
        })
        .unwrap_or_else(|| "未命名文章".into());

    let (valid_citations, invalid_citations, citation_coverage) = if let Some(bundle) = &run.evidence_bundle {
        let audit = audit_article_citations(&clean_md, bundle);
        (audit.valid_refs, audit.invalid_refs, audit.coverage)
    } else {
        (Vec::new(), Vec::new(), 1.0)
    };
    if let Some(prev_art) = &run.article {
        let _ = st
            .pg
            .push_article_revision(
                run.tenant_id,
                run.id,
                &prev_art.title,
                &prev_art.markdown,
                &prev_art.article_sha256,
                "手动保存改稿",
            )
            .await;
    }
    let article_id = run.article.as_ref().map(|a| a.id).unwrap_or_else(Uuid::now_v7);
    let new_hash = sha256_hex(clean_md.as_bytes());

    run.article = Some(ArticleDraft {
        id: article_id,
        run_id: run.id,
        topic_id: run.topic_id,
        title,
        markdown: clean_md,
        article_sha256: new_hash.clone(),
        valid_citations,
        invalid_citations,
        citation_coverage,
        created_at: Utc::now(),
    });
    run.status = "awaiting_human_approval".into();
    run.updated_at = Utc::now();

    if let Err(e) = st.pg.upsert_run(&run).await {
        return (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": e.to_string() }))).into_response();
    }
    let _ = st
        .pg
        .append_audit_chain(
            run.tenant_id,
            "editor_assistant",
            "article_edited_rehash",
            article_id,
            serde_json::json!({ "article_sha256": new_hash }),
        )
        .await;
    (StatusCode::OK, Json(run)).into_response()
}

/// One-click Write -> Verify -> Revise loop:
/// revises the current article against the latest `verify_review_completed` findings via `ModelRole::Draft`,
/// updates `article_sha256` (requiring fresh Ed25519 approval), and re-runs `ModelRole::Verify`.
pub async fn revise_article(
    State(st): State<GatewayState>,
    Path(run_id): Path<Uuid>,
    body: Option<Json<ReviseDto>>,
) -> impl IntoResponse {
    if !st.router.has_ready_provider(ModelRole::Draft).await {
        return (StatusCode::SERVICE_UNAVAILABLE, Json(serde_json::json!({ "error": "未配置可用主笔模型（draft 角色）" }))).into_response();
    }
    let mut run = match st.pg.get_run(run_id).await {
        Ok(Some(r)) => r,
        Ok(None) => return (StatusCode::NOT_FOUND, Json(serde_json::json!({ "error": "任务不存在" }))).into_response(),
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": e.to_string() }))).into_response(),
    };
    let Some(prev_article) = run.article.clone() else {
        return (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "error": "任务尚未生成文章，无法修订" }))).into_response();
    };
    let Some(bundle) = run.evidence_bundle.clone() else {
        return (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "error": "缺少冻结证据包，无法做保真修订" }))).into_response();
    };

    let extra_note = body
        .and_then(|Json(b)| b.extra_note)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    // Fetch newest `verify_review_completed` audit strictly by `seq_id` descending.
    let trace_val = st.pg.fetch_run_trace(default_tenant_id(), run_id).await.ok().flatten();
    let latest_verify = trace_val
        .as_ref()
        .and_then(|t| t.get("audits"))
        .and_then(|v| v.as_array())
        .and_then(|arr| {
            arr.iter()
                .filter(|a| a.get("action").and_then(|x| x.as_str()) == Some("verify_review_completed"))
                .max_by_key(|a| a.get("seq_id").and_then(|x| x.as_i64()).unwrap_or(0))
        });

    let issues_text = latest_verify
        .and_then(|a| a.pointer("/payload/issues"))
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .enumerate()
                .map(|(i, it)| {
                    format!(
                        "{}. [{}] 原文：「{}」→ 建议：{}",
                        i + 1,
                        it.get("type").and_then(|x| x.as_str()).unwrap_or("style"),
                        it.get("excerpt").and_then(|x| x.as_str()).unwrap_or(""),
                        it.get("reason").and_then(|x| x.as_str()).unwrap_or("")
                    )
                })
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default();

    if issues_text.is_empty() && extra_note.is_none() {
        return (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "error": "当前没有待修订的审校问题（也未填写补充修改要求）" }))).into_response();
    }

    let evidence_text = bundle
        .items
        .iter()
        .map(|e| format!("[{}] {}（{}）：“{}”", e.ref_code, e.source_title, e.authority_tier.label(), e.verbatim_quote))
        .collect::<Vec<_>>()
        .join("\n");

    let mut prompt_parts = vec![
        format!("【冻结证据包（仅可引用以下编号）】\n{evidence_text}"),
        format!("【上一版稿件】\n{}", prev_article.markdown),
    ];
    if !issues_text.is_empty() {
        prompt_parts.push(format!("【审校问题清单（逐条修复）】\n{issues_text}"));
    }
    if let Some(note) = &extra_note {
        prompt_parts.push(format!("【编辑补充要求】\n{note}"));
    }

    let policy = st.router.policy().await;
    let draft_resp = match st
        .router
        .complete(LlmRequest {
            role: ModelRole::Draft,
            static_system_prefix: policy.reviser_prompt.clone(),
            user_prompt: prompt_parts.join("\n\n"),
            temperature: policy.reviser_temperature,
            json_mode: false,
            prefer_pro: true,
        })
        .await
    {
        Ok(r) => r,
        Err(e) => return (StatusCode::BAD_GATEWAY, Json(serde_json::json!({ "error": format!("修订模型调用失败：{e}") }))).into_response(),
    };

    let revised_md = draft_resp.content.trim().to_string();
    if revised_md.chars().count() < 120 {
        return (StatusCode::BAD_GATEWAY, Json(serde_json::json!({ "error": "修订结果过短，已保留原稿不做覆盖" }))).into_response();
    }

    let title = revised_md
        .lines()
        .find(|l| !l.trim().is_empty())
        .map(|l| l.trim_start_matches('#').trim().to_string())
        .unwrap_or_else(|| prev_article.title.clone());
    let audit = audit_article_citations(&revised_md, &bundle);
    let new_hash = sha256_hex(revised_md.as_bytes());

    run.usage.input_tokens += draft_resp.input_tokens;
    run.usage.cached_input_tokens += draft_resp.cached_input_tokens;
    run.usage.output_tokens += draft_resp.output_tokens;
    run.usage.cost_usd += draft_resp.cost_usd;

    let _ = st
        .pg
        .push_article_revision(
            run.tenant_id,
            run.id,
            &prev_article.title,
            &prev_article.markdown,
            &prev_article.article_sha256,
            "全文审校修订",
        )
        .await;

    run.article = Some(ArticleDraft {
        id: prev_article.id,
        run_id: run.id,
        topic_id: run.topic_id,
        title,
        markdown: revised_md.clone(),
        article_sha256: new_hash.clone(),
        valid_citations: audit.valid_refs.clone(),
        invalid_citations: audit.invalid_refs.clone(),
        citation_coverage: audit.coverage,
        created_at: Utc::now(),
    });
    run.status = "awaiting_human_approval".into();
    run.updated_at = Utc::now();

    if let Err(e) = st.pg.upsert_run(&run).await {
        return (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": e.to_string() }))).into_response();
    }
    let _ = st
        .pg
        .append_audit_chain(
            run.tenant_id,
            "draft-revise-agent",
            "article_revised_from_verify",
            prev_article.id,
            serde_json::json!({
                "prev_article_sha256": prev_article.article_sha256,
                "new_article_sha256": new_hash,
                "provider_id": draft_resp.provider_id,
                "model": draft_resp.model,
                "latency_ms": draft_resp.latency_ms,
                "used_fallback": draft_resp.used_fallback,
                "prev_excerpt": prev_article.markdown.chars().take(240).collect::<String>(),
            }),
        )
        .await;

    // Immediately re-verify the revised draft via ModelRole::Verify (non-destructive if upstream fails).
    let mut verify_summary_json = serde_json::Value::Null;
    let mut total_cost = draft_resp.cost_usd;
    if st.router.has_ready_provider(ModelRole::Verify).await {
        let review_prompt = format!("【冻结证据包】\n{evidence_text}\n\n【待审稿件】\n{revised_md}");
        if let Ok(v_resp) = st
            .router
            .complete(LlmRequest {
                role: ModelRole::Verify,
                static_system_prefix: policy.reviewer_prompt.clone(),
                user_prompt: review_prompt,
                temperature: policy.reviewer_temperature,
                json_mode: true,
                prefer_pro: true,
            })
            .await
        {
            run.usage.input_tokens += v_resp.input_tokens;
            run.usage.cached_input_tokens += v_resp.cached_input_tokens;
            run.usage.output_tokens += v_resp.output_tokens;
            run.usage.cost_usd += v_resp.cost_usd;
            total_cost += v_resp.cost_usd;
            let _ = st.pg.upsert_run(&run).await;

            if let Ok(rep) = parse_verify_report(&v_resp.content) {
                let note = if rep.summary.trim().is_empty() {
                    format!("发现 {} 项提示", rep.issues.len())
                } else {
                    rep.summary.trim().to_string()
                };
                let payload = serde_json::json!({
                    "verdict": rep.verdict,
                    "issue_count": rep.issues.len(),
                    "summary": note,
                    "issues": rep.issues.iter().take(6).map(|i| serde_json::json!({
                        "type": i.issue_type,
                        "excerpt": i.excerpt,
                        "reason": i.reason,
                    })).collect::<Vec<_>>(),
                    "provider_id": v_resp.provider_id,
                    "model": v_resp.model,
                    "latency_ms": v_resp.latency_ms,
                    "used_fallback": v_resp.used_fallback,
                });
                let _ = st
                    .pg
                    .append_audit_chain(
                        run.tenant_id,
                        "verify-agent",
                        "verify_review_completed",
                        prev_article.id,
                        payload.clone(),
                    )
                    .await;
                let status_label = if rep.verdict.eq_ignore_ascii_case("pass") { "通过" } else { "建议修订" };
                let cp_summary = format!(
                    "复核{status_label}（{} 项提示）：{note} · 模型 {}/{}",
                    rep.issues.len(),
                    v_resp.provider_id,
                    v_resp.model
                );
                let _ = st
                    .pg
                    .insert_checkpoint(&AgentCheckpoint {
                        id: Uuid::now_v7(),
                        tenant_id: run.tenant_id,
                        run_id: run.id,
                        branch_id: run.topic_id,
                        parent_checkpoint_id: None,
                        node_name: "verify_and_review".into(),
                        idempotency_key: format!("revise-verify-{}-{}", run.id, Uuid::now_v7()),
                        status: "completed".into(),
                        summary: cp_summary,
                        input_tokens: v_resp.input_tokens as i64,
                        cached_input_tokens: v_resp.cached_input_tokens as i64,
                        output_tokens: v_resp.output_tokens as i64,
                        cost_usd: v_resp.cost_usd,
                        latency_ms: v_resp.latency_ms as i64,
                        created_at: Utc::now(),
                    })
                    .await;
                verify_summary_json = payload;
            }
        }
    }

    (
        StatusCode::OK,
        Json(serde_json::json!({
            "ok": true,
            "previous_sha256": prev_article.article_sha256,
            "new_sha256": new_hash,
            "previous_markdown": prev_article.markdown,
            "revised_markdown": revised_md,
            "valid_citations": audit.valid_refs.len(),
            "invalid_citations": audit.invalid_refs.len(),
            "citation_coverage": audit.coverage,
            "draft_model": format!("{}/{}", draft_resp.provider_id, draft_resp.model),
            "cost_usd": total_cost,
            "verify": verify_summary_json,
        })),
    )
        .into_response()
}

#[utoipa::path(post, path = "/api/v1/runs/{run_id}/approval", request_body = ApprovalDto, responses((status = 200)))]
pub async fn decide_approval(State(st): State<GatewayState>, Path(run_id): Path<Uuid>, Json(body): Json<ApprovalDto>) -> impl IntoResponse {
    let mut client = match OrchestratorServiceClient::connect(st.orchestrator_grpc_url.clone()).await {
        Ok(c) => c,
        Err(e) => return (StatusCode::BAD_GATEWAY, Json(serde_json::json!({ "error": e.to_string() }))).into_response(),
    };
    match client
        .submit_human_approval(HumanApprovalRequest {
            tenant_id: default_tenant_id().to_string(),
            run_id: run_id.to_string(),
            approver_user_id: body.approver_user_id,
            approved: body.approved,
            comment: body.comment.unwrap_or_default(),
        })
        .await
    {
        Ok(r) => {
            let i = r.into_inner();
            (StatusCode::OK, Json(serde_json::json!({
                "run_status": i.run_status,
                "draft_id": i.draft_id,
                "publish_mode": i.publish_mode,
                "audit_entry_hash": i.audit_entry_hash,
            }))).into_response()
        }
        Err(e) => (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "error": e.message() }))).into_response(),
    }
}

/// Real gRPC-to-SSE bridge streaming AG-UI 1.0 frames from `intel-orchestrator`.
pub async fn stream_run_events(
    State(st): State<GatewayState>,
    Path(run_id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<Sse<impl Stream<Item = Result<Event, Infallible>>>, StatusCode> {
    let last_event_seq: u64 = headers
        .get("last-event-id")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let mut client = OrchestratorServiceClient::connect(st.orchestrator_grpc_url.clone())
        .await
        .map_err(|_| StatusCode::BAD_GATEWAY)?;
    let grpc_stream = client
        .stream_run_events(StreamRunEventsRequest {
            tenant_id: default_tenant_id().to_string(),
            run_id: run_id.to_string(),
            last_event_seq,
        })
        .await
        .map_err(|_| StatusCode::BAD_GATEWAY)?
        .into_inner();

    let sse = grpc_stream.filter_map(|item| match item {
        Ok(frame) => {
            let data = serde_json::json!({
                "seq": frame.seq,
                "run_id": frame.run_id,
                "event_type": frame.event_type,
                "node_id": frame.node_id,
                "message": frame.message,
                "payload": serde_json::from_str::<serde_json::Value>(&frame.payload_json).unwrap_or_default(),
                "emitted_at_ms": frame.emitted_at_ms,
            })
            .to_string();
            Some(Ok(Event::default().id(frame.seq.to_string()).event(frame.event_type).data(data)))
        }
        Err(_) => None,
    });
    Ok(Sse::new(sse).keep_alive(KeepAlive::new().interval(Duration::from_secs(15))))
}
