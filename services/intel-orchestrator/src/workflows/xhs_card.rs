use crate::pipeline::{record_checkpoint, OrchestratorHandle, CANCELLED_ERR};
use chrono::Utc;
use domain_core::{enforce_xhs_title_limit, xhs_title_units, WorkflowRun, WORKFLOW_KIND_XHS_CARD};
use ports::{ImageGenPort, ImageGenRequest, KnowledgeStorePort, LlmPort, LlmRequest, ModelRole};
use std::time::Instant;
use uuid::Uuid;

fn detect_image_ct(bytes: &[u8]) -> &'static str {
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        "image/jpeg"
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        "image/webp"
    } else {
        "image/png"
    }
}

fn strip_json_fences(raw: &str) -> &str {
    let trimmed = raw.trim();
    trimmed
        .strip_prefix("```json")
        .or_else(|| trimmed.strip_prefix("```"))
        .map(str::trim)
        .and_then(|s| s.strip_suffix("```"))
        .map(str::trim)
        .unwrap_or(trimmed)
}

pub(crate) async fn execute_xhs_card(
    h: &OrchestratorHandle,
    run: &mut WorkflowRun,
    branch_id: Uuid,
) -> Result<(), String> {
    let policy = h.router.policy().await;
    let max_cards = policy.image_max_batch.clamp(1, 8);
    let input = run.input_json.clone().unwrap_or_else(|| serde_json::json!({}));
    let topic = input
        .get("topic")
        .or_else(|| input.get("prompt"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(run.objective.trim())
        .to_string();
    let count = input
        .get("count")
        .and_then(|v| v.as_u64())
        .unwrap_or(3)
        .clamp(1, max_cards as u64) as usize;
    let size = input
        .get("size")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("864x1152")
        .to_string();
    let style_hint = input
        .get("style_hint")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from);
    let source_run_id = input
        .get("source_run_id")
        .and_then(|v| v.as_str())
        .and_then(|s| Uuid::parse_str(s.trim()).ok());
    let mut source_article_block = String::new();
    if let Some(src_id) = source_run_id
        && let Ok(Some(src_run)) = h.pg.get_run(src_id).await
        && let Some(art) = src_run.article
    {
        let excerpt: String = art.markdown.chars().take(4200).collect();
        source_article_block = format!(
            "\n\n【原始定稿长文（严格基于此文提炼改编，不得编造超出此文的数据与结论）】\n标题：{}\n正文：\n{}",
            art.title, excerpt
        );
    }

    if topic.is_empty() {
        return Err("小红书图文主题不能为空".into());
    }
    let Some(seaweed) = h.seaweed.clone() else {
        return Err("未配置 SEAWEEDFS_S3_URL，无法保存套图产物".into());
    };
    if !h.router.has_ready_provider(ModelRole::Image).await {
        return Err("未配置可用生图模型（image 角色）".into());
    }
    if !h.router.has_ready_provider(ModelRole::Assist).await {
        return Err("未配置可用策划模型（assist 角色）".into());
    }

    h.emit_frame(
        run.id,
        "RUN_STARTED",
        "xhs-plan",
        &format!("启动小红书图文套图工作流：{count} 张 · {size}"),
        serde_json::json!({ "workflow_kind": WORKFLOW_KIND_XHS_CARD, "count": count }),
    )
    .await?;

    // 1. Plan note copy + card visual prompts via ModelRole::Assist
    run.usage.enforce(&run.budget).map_err(|e| e.to_string())?;
    run.usage.turns_used += 1;
    run.status = "planning_cards".into();
    run.updated_at = Utc::now();
    h.pg.upsert_run(run).await.map_err(|e| e.to_string())?;

    let t0 = Instant::now();
    let pref_block = policy.writing_preferences_block();
    let plan_sys = format!(
        "{}{}\n\n请扩展输出严格合法 JSON 对象：\n{{\n  \"title\": \"≤20个汉字单位的爆款标题（中文算1、英文数字算0.5）\",\n  \"body\": \"分段清晰、口语自然的小红书正文（不含编造数据，不要保留 [E#] 原始编号）\",\n  \"tags\": [\"标签1\", \"标签2\", \"标签3\"],\n  \"cards\": [\n    {{ \"caption\": \"本页核心卖点短句\", \"prompt\": \"竖版 3:4 简洁高级中文插画/摄影描述，无任何文字、无水印\" }}\n  ]\n}}\ncards 数组必须恰好包含 {count} 项，第 1 项为封面，其余为内容页。",
        policy.derive_xhs_prompt,
        if pref_block.is_empty() { String::new() } else { format!("\n\n{pref_block}") }
    );
    let style_line = style_hint
        .as_deref()
        .map(|s| format!("\n视觉风格偏好：{s}"))
        .unwrap_or_default();
    let resp = h
        .router
        .complete(LlmRequest {
            role: ModelRole::Assist,
            static_system_prefix: plan_sys,
            user_prompt: format!("主题：{topic}\n卡片张数：{count}{style_line}{source_article_block}"),
            temperature: policy.derive_temperature,
            json_mode: true,
            prefer_pro: false,
        })
        .await
        .map_err(|e| format!("图文策划失败：{e}"))?;

    run.usage.input_tokens += resp.input_tokens;
    run.usage.cached_input_tokens += resp.cached_input_tokens;
    run.usage.output_tokens += resp.output_tokens;
    run.usage.cost_usd += resp.cost_usd;

    let plan_val: serde_json::Value = serde_json::from_str(strip_json_fences(&resp.content))
        .unwrap_or_else(|_| serde_json::json!({ "title": topic, "body": resp.content, "tags": [], "cards": [] }));
    let raw_title = plan_val
        .get("title")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(&topic);
    let note_title = enforce_xhs_title_limit(raw_title, 20.0);
    let title_units = xhs_title_units(&note_title);
    let note_body = plan_val
        .get("body")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let tags: Vec<String> = plan_val
        .get("tags")
        .and_then(|v| v.as_array())
        .map(|arr| arr.iter().filter_map(|x| x.as_str().map(String::from)).take(8).collect())
        .unwrap_or_default();

    let mut planned_cards: Vec<(String, String)> = plan_val
        .get("cards")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|c| {
                    let p = c.get("prompt")?.as_str()?.trim().to_string();
                    if p.is_empty() {
                        return None;
                    }
                    let cap = c.get("caption").and_then(|x| x.as_str()).unwrap_or("").trim().to_string();
                    Some((cap, p))
                })
                .take(count)
                .collect()
        })
        .unwrap_or_default();
    while planned_cards.len() < count {
        let idx = planned_cards.len() + 1;
        planned_cards.push((
            format!("要点 {idx}"),
            format!("极简小红书竖版插画，主题「{topic}」第 {idx} 页，{}无文字，无水印", style_hint.as_deref().map(|s| format!("{s}，")).unwrap_or_default()),
        ));
    }

    let cp_plan = record_checkpoint(
        h,
        run,
        branch_id,
        None,
        "plan_xhs_cards",
        format!("完成《{note_title}》文案与 {} 页视觉策划 · {}/{}", planned_cards.len(), resp.provider_id, resp.model),
        resp.input_tokens as i64,
        resp.cached_input_tokens as i64,
        resp.output_tokens as i64,
        resp.cost_usd,
        t0.elapsed().as_millis() as i64,
    )
    .await;

    // 2. Render each card sequentially via ImageGenPort (fresh HTTP/1.1, incremental save, partial success)
    run.status = "generating_images".into();
    run.updated_at = Utc::now();
    h.pg.upsert_run(run).await.map_err(|e| e.to_string())?;

    let t1 = Instant::now();
    let mut cards_out = Vec::new();
    let mut failures = Vec::new();
    let mut last_model = String::new();
    let mut total_gen_cost = 0.0f64;

    for (idx, (caption, prompt)) in planned_cards.iter().enumerate() {
        h.check_cancelled()?;
        if let Err(e) = run.usage.enforce(&run.budget) {
            failures.push(serde_json::json!({ "index": idx + 1, "error": e.to_string() }));
            break;
        }
        run.usage.tool_calls_used += 1;
        let first_try = tokio::select! {
            _ = h.wait_cancelled() => return Err(CANCELLED_ERR.into()),
            res = h.router.generate(ImageGenRequest {
                prompt: prompt.clone(),
                size: size.clone(),
                style_hint: style_hint.clone(),
            }) => res,
        };
        let gen_res = match first_try {
            Ok(r) => Ok(r),
            Err(e) => {
                tracing::warn!(run_id = %run.id, card = idx + 1, error = %e, "retrying xhs card once");
                tokio::select! {
                    _ = h.wait_cancelled() => return Err(CANCELLED_ERR.into()),
                    _ = tokio::time::sleep(std::time::Duration::from_millis(1200)) => {}
                }
                tokio::select! {
                    _ = h.wait_cancelled() => return Err(CANCELLED_ERR.into()),
                    res = h.router.generate(ImageGenRequest {
                        prompt: prompt.clone(),
                        size: size.clone(),
                        style_hint: style_hint.clone(),
                    }) => res,
                }
            }
        };
        let img = match gen_res {
            Ok(r) => r,
            Err(e) => {
                failures.push(serde_json::json!({
                    "index": idx + 1,
                    "caption": caption,
                    "prompt": prompt,
                    "error": format!("第 {} 页失败：{e}", idx + 1)
                }));
                continue;
            }
        };
        let ct = detect_image_ct(&img.bytes);
        let image_id = Uuid::now_v7();
        let key = format!("{}/studio/{}/{}", run.tenant_id, run.id, image_id);
        let Ok(s3_uri) = seaweed.put_raw_object(&key, ct, &img.bytes).await else {
            failures.push(serde_json::json!({ "index": idx + 1, "error": "写入 SeaweedFS 失败" }));
            continue;
        };
        run.usage.cost_usd += img.estimated_cost_usd;
        total_gen_cost += img.estimated_cost_usd;
        last_model = format!("{}/{}", img.provider_id, img.model);

        cards_out.push(serde_json::json!({
            "image_id": image_id,
            "index": idx + 1,
            "caption": caption,
            "prompt": prompt,
            "size": size,
            "content_type": ct,
            "bytes": img.bytes.len(),
            "s3_uri": s3_uri,
            "preview_url": format!("/api/v1/runs/{}/studio-images/{image_id}", run.id),
            "provider_id": img.provider_id,
            "model": img.model,
            "latency_ms": img.latency_ms,
        }));

        run.artifact_json = Some(serde_json::json!({
            "kind": WORKFLOW_KIND_XHS_CARD,
            "source_run_id": source_run_id,
            "title": note_title,
            "title_units": title_units,
            "body": note_body,
            "tags": tags,
            "size": size,
            "images": cards_out,
            "failures": failures,
            "created_at": Utc::now(),
        }));
        run.updated_at = Utc::now();
        let _ = h.pg.upsert_run(run).await;
    }

    if cards_out.is_empty() {
        return Err("所有小红书卡片均生成失败".into());
    }

    let _ = record_checkpoint(
        h,
        run,
        branch_id,
        cp_plan,
        "generate_xhs_cards",
        format!("生成并归档 {}/{} 页卡片 · {last_model}", cards_out.len(), planned_cards.len()),
        0,
        0,
        0,
        total_gen_cost,
        t1.elapsed().as_millis() as i64,
    )
    .await;

    let _ = h
        .pg
        .append_audit_chain(
            run.tenant_id,
            "xhs-card-studio",
            "xhs_cards_generated",
            run.id,
            serde_json::json!({ "succeeded": cards_out.len(), "failed": failures.len(), "size": size }),
        )
        .await;

    run.status = "completed".into();
    run.error = if failures.is_empty() {
        None
    } else {
        Some(format!("部分成功：{}/{} 页完成", cards_out.len(), planned_cards.len()))
    };
    run.updated_at = Utc::now();
    h.pg.upsert_run(run).await.map_err(|e| e.to_string())?;
    h.emit_frame(
        run.id,
        "RUN_FINISHED",
        "xhs-gallery",
        &format!("小红书套图已完成：{}/{} 页", cards_out.len(), planned_cards.len()),
        serde_json::json!({ "count": cards_out.len(), "failed": failures.len() }),
    )
    .await?;
    Ok(())
}
