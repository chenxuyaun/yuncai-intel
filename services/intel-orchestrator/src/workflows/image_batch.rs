use crate::pipeline::{record_checkpoint, OrchestratorHandle, CANCELLED_ERR};
use chrono::Utc;
use domain_core::{ImageBatchInput, WorkflowRun, WORKFLOW_KIND_IMAGE_BATCH};
use ports::{ImageGenPort, ImageGenRequest, KnowledgeStorePort, LlmPort, LlmRequest, ModelRole};
use std::time::Instant;
use uuid::Uuid;

fn detect_image_content_type(bytes: &[u8]) -> &'static str {
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        "image/jpeg"
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        "image/webp"
    } else {
        "image/png"
    }
}

fn parse_expanded_prompts(raw: &str, expected: usize) -> Option<Vec<String>> {
    let trimmed = raw.trim();
    let stripped = trimmed
        .strip_prefix("```json")
        .or_else(|| trimmed.strip_prefix("```"))
        .map(str::trim)
        .and_then(|s| s.strip_suffix("```"))
        .map(str::trim)
        .unwrap_or(trimmed);
    let val: serde_json::Value = serde_json::from_str(stripped).ok()?;
    let arr = val.get("prompts")?.as_array()?;
    let list: Vec<String> = arr
        .iter()
        .filter_map(|x| x.as_str().map(|s| s.trim().to_string()))
        .filter(|s| !s.is_empty())
        .take(expected)
        .collect();
    if list.is_empty() { None } else { Some(list) }
}

pub(crate) async fn execute_image_batch(
    h: &OrchestratorHandle,
    run: &mut WorkflowRun,
    branch_id: Uuid,
) -> Result<(), String> {
    let policy = h.router.policy().await;
    let input: ImageBatchInput = run
        .input_json
        .clone()
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_else(|| ImageBatchInput {
            prompt: run.objective.clone(),
            count: 1,
            size: "1024x576".into(),
            style_hint: None,
            expand_prompt: true,
        })
        .normalized_with_max(policy.image_max_batch);

    if input.prompt.is_empty() {
        return Err("生图主题 prompt 不能为空".into());
    }

    let Some(seaweed) = h.seaweed.clone() else {
        return Err("未配置 SEAWEEDFS_S3_URL，无法持久化生图产物".into());
    };
    if !h.router.has_ready_provider(ModelRole::Image).await {
        return Err("未配置可用生图模型（image 角色），请在模型中心配置后重试".into());
    }

    h.emit_frame(
        run.id,
        "RUN_STARTED",
        "prompt-expand",
        &format!("启动独立生图工作流：{} 张 · {}", input.count, input.size),
        serde_json::json!({ "workflow_kind": WORKFLOW_KIND_IMAGE_BATCH, "count": input.count, "size": input.size }),
    )
    .await?;

    // 1. Optional prompt expansion via ModelRole::Assist
    let mut prompts: Vec<String> = Vec::new();
    let mut cp_expand = None;
    if input.expand_prompt && h.router.has_ready_provider(ModelRole::Assist).await {
        run.usage.enforce(&run.budget).map_err(|e| e.to_string())?;
        run.usage.turns_used += 1;
        run.status = "expanding_prompt".into();
        run.updated_at = Utc::now();
        h.pg.upsert_run(run).await.map_err(|e| e.to_string())?;
        let t0 = Instant::now();
        let style_line = input
            .style_hint
            .as_deref()
            .map(|s| format!("\n视觉风格偏好：{s}"))
            .unwrap_or_default();
        let user_prompt = format!(
            "画面主题：{}\n目标数量：{} 条\n画面尺寸：{}{style_line}",
            input.prompt, input.count, input.size
        );
        match h
            .router
            .complete(LlmRequest {
                role: ModelRole::Assist,
                static_system_prefix: policy.image_expand_prompt.clone(),
                user_prompt,
                temperature: policy.image_expand_temperature,
                json_mode: true,
                prefer_pro: false,
            })
            .await
        {
            Ok(resp) => {
                run.usage.input_tokens += resp.input_tokens;
                run.usage.cached_input_tokens += resp.cached_input_tokens;
                run.usage.output_tokens += resp.output_tokens;
                run.usage.cost_usd += resp.cost_usd;
                if let Some(list) = parse_expanded_prompts(&resp.content, input.count as usize) {
                    prompts = list;
                }
                cp_expand = record_checkpoint(
                    h,
                    run,
                    branch_id,
                    None,
                    "expand_prompt",
                    format!(
                        "扩写 {} 条视觉提示词 · 模型 {}/{}",
                        prompts.len().max(1),
                        resp.provider_id,
                        resp.model
                    ),
                    resp.input_tokens as i64,
                    resp.cached_input_tokens as i64,
                    resp.output_tokens as i64,
                    resp.cost_usd,
                    t0.elapsed().as_millis() as i64,
                )
                .await;
            }
            Err(e) => {
                tracing::warn!(error = %e, "prompt expansion failed; falling back to raw prompt");
                cp_expand = record_checkpoint(
                    h,
                    run,
                    branch_id,
                    None,
                    "expand_prompt",
                    format!("提示词扩写降级为原始输入（{e}）"),
                    0,
                    0,
                    0,
                    0.0,
                    t0.elapsed().as_millis() as i64,
                )
                .await;
            }
        }
        h.emit_frame(
            run.id,
            "STEP_FINISHED",
            "prompt-expand",
            &format!("已准备 {} 条生图提示词", prompts.len().max(1)),
            serde_json::json!({ "count": prompts.len().max(1) }),
        )
        .await?;
    }

    while prompts.len() < input.count as usize {
        let base = if let Some(style) = &input.style_hint {
            format!("{}，{style}，无文字，无水印", input.prompt)
        } else {
            format!("{}，无文字，无水印", input.prompt)
        };
        prompts.push(base);
    }
    prompts.truncate(input.count as usize);

    // 2. Generate images via ImageGenPort and store raw bytes in SeaweedFS
    run.status = "generating_images".into();
    run.updated_at = Utc::now();
    h.pg.upsert_run(run).await.map_err(|e| e.to_string())?;
    h.emit_frame(
        run.id,
        "STEP_STARTED",
        "image-gen",
        &format!("正在生成 {} 张图片并归档至 SeaweedFS…", prompts.len()),
        serde_json::json!({ "count": prompts.len() }),
    )
    .await?;

    let t1 = Instant::now();
    let mut images = Vec::new();
    let mut failures = Vec::new();
    let mut last_model_tag = String::new();
    let mut any_pricing_unknown = false;
    let mut total_gen_cost = 0.0f64;

    for (idx, p) in prompts.iter().enumerate() {
        h.check_cancelled()?;
        if let Err(e) = run.usage.enforce(&run.budget) {
            failures.push(serde_json::json!({ "index": idx + 1, "error": e.to_string() }));
            break;
        }
        run.usage.tool_calls_used += 1;
        let gen_res = tokio::select! {
            _ = h.wait_cancelled() => return Err(CANCELLED_ERR.into()),
            res = h.router.generate(ImageGenRequest {
                prompt: p.clone(),
                size: input.size.clone(),
                style_hint: input.style_hint.clone(),
            }) => res,
        };
        let gen_res = match gen_res {
            Ok(r) => Ok(r),
            Err(e) => {
                let msg = e.to_string();
                let transient = msg.contains("timed out")
                    || msg.contains("reset")
                    || msg.contains("connect")
                    || msg.contains("502")
                    || msg.contains("503")
                    || msg.contains("504");
                if transient {
                    tracing::warn!(run_id = %run.id, index = idx + 1, error = %msg, "retrying image generation once after transient failure");
                    tokio::select! {
                        _ = h.wait_cancelled() => return Err(CANCELLED_ERR.into()),
                        _ = tokio::time::sleep(std::time::Duration::from_millis(1200)) => {}
                    }
                    tokio::select! {
                        _ = h.wait_cancelled() => return Err(CANCELLED_ERR.into()),
                        res = h.router.generate(ImageGenRequest {
                            prompt: p.clone(),
                            size: input.size.clone(),
                            style_hint: input.style_hint.clone(),
                        }) => res,
                    }
                } else {
                    Err(e)
                }
            }
        };

        let res = match gen_res {
            Ok(r) => r,
            Err(e) => {
                let err_msg = format!("第 {} 张生图失败：{e}", idx + 1);
                tracing::warn!(run_id = %run.id, error = %err_msg, "image slot failed; preserving completed images");
                failures.push(serde_json::json!({
                    "index": idx + 1,
                    "prompt": p,
                    "error": err_msg
                }));
                continue;
            }
        };

        let ct = detect_image_content_type(&res.bytes);
        let image_id = Uuid::now_v7();
        let key = format!("{}/studio/{}/{}", run.tenant_id, run.id, image_id);
        let s3_uri = match seaweed.put_raw_object(&key, ct, &res.bytes).await {
            Ok(u) => u,
            Err(e) => {
                failures.push(serde_json::json!({ "index": idx + 1, "error": format!("写入 SeaweedFS 失败：{e}") }));
                continue;
            }
        };

        run.usage.cost_usd += res.estimated_cost_usd;
        total_gen_cost += res.estimated_cost_usd;
        any_pricing_unknown |= res.pricing_unknown;
        last_model_tag = format!("{}/{}", res.provider_id, res.model);

        images.push(serde_json::json!({
            "image_id": image_id,
            "index": idx + 1,
            "prompt": p,
            "size": input.size,
            "content_type": ct,
            "bytes": res.bytes.len(),
            "s3_uri": s3_uri,
            "preview_url": format!("/api/v1/runs/{}/studio-images/{image_id}", run.id),
            "provider_id": res.provider_id,
            "model": res.model,
            "latency_ms": res.latency_ms,
            "estimated_cost_usd": res.estimated_cost_usd,
            "pricing_unknown": res.pricing_unknown,
        }));

        // Persist incrementally so completed images appear live and are never lost if a later slot fails.
        run.artifact_json = Some(serde_json::json!({
            "kind": WORKFLOW_KIND_IMAGE_BATCH,
            "expanded_prompts": prompts,
            "size": input.size,
            "images": images,
            "failures": failures,
            "created_at": Utc::now(),
        }));
        run.updated_at = Utc::now();
        let _ = h.pg.upsert_run(run).await;
        let _ = h
            .emit_frame(
                run.id,
                "STATE_DELTA",
                "seaweedfs-studio",
                &format!("已完成第 {}/{} 张并归档至 SeaweedFS", images.len(), prompts.len()),
                serde_json::json!({ "done": images.len(), "total": prompts.len() }),
            )
            .await;
    }

    if images.is_empty() {
        let msg = failures
            .first()
            .and_then(|f| f.get("error").and_then(|v| v.as_str()))
            .unwrap_or("所有图片生成均失败")
            .to_string();
        return Err(msg);
    }

    let artifact = serde_json::json!({
        "kind": WORKFLOW_KIND_IMAGE_BATCH,
        "expanded_prompts": prompts,
        "size": input.size,
        "images": images,
        "failures": failures,
        "created_at": Utc::now(),
    });
    run.artifact_json = Some(artifact);

    let fail_note = if failures.is_empty() {
        String::new()
    } else {
        format!("（{} 张失败已保留成功图）", failures.len())
    };
    let _ = record_checkpoint(
        h,
        run,
        branch_id,
        cp_expand,
        "generate_images",
        format!(
            "生成并归档 {}/{} 张图片{fail_note} · {}{}",
            images.len(),
            prompts.len(),
            last_model_tag,
            if any_pricing_unknown { " [未定价]" } else { "" }
        ),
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
            "image-studio",
            "studio_images_generated",
            run.id,
            serde_json::json!({
                "succeeded": images.len(),
                "failed": failures.len(),
                "size": input.size,
                "model": last_model_tag,
            }),
        )
        .await;

    run.status = "completed".into();
    run.error = if failures.is_empty() {
        None
    } else {
        Some(format!("部分成功：{}/{} 张完成（其余超时/失败）", images.len(), prompts.len()))
    };
    run.updated_at = Utc::now();
    h.pg.upsert_run(run).await.map_err(|e| e.to_string())?;
    h.emit_frame(
        run.id,
        "RUN_FINISHED",
        "seaweedfs-studio",
        &format!("已完成 {}/{} 张图片生成与 SeaweedFS 归档{fail_note}", images.len(), prompts.len()),
        serde_json::json!({ "count": images.len(), "failed": failures.len() }),
    )
    .await?;
    Ok(())
}
