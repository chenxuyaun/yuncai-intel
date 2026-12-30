pub(crate) mod image_batch;
pub(crate) mod xhs_card;

use crate::pipeline::{execute_pipeline, OrchestratorHandle};
use domain_core::{
    parse_workflow_kind, WorkflowRun, WORKFLOW_KIND_IMAGE_BATCH, WORKFLOW_KIND_INTEL_ARTICLE,
    WORKFLOW_KIND_XHS_CARD,
};
use std::future::Future;
use std::pin::Pin;
use uuid::Uuid;

pub(crate) struct WorkflowContext<'a> {
    pub(crate) handle: &'a OrchestratorHandle,
    pub(crate) run: &'a mut WorkflowRun,
    pub(crate) branch_id: Uuid,
    pub(crate) query: &'a str,
    pub(crate) max_sources: u32,
    pub(crate) traceparent: &'a str,
}

pub(crate) trait WorkflowRunner: Send + Sync {
    #[allow(dead_code)]
    fn kind(&self) -> &'static str;
    fn run<'a>(&'a self, ctx: WorkflowContext<'a>) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send + 'a>>;
}

struct IntelArticleRunner;

impl WorkflowRunner for IntelArticleRunner {
    fn kind(&self) -> &'static str {
        WORKFLOW_KIND_INTEL_ARTICLE
    }

    fn run<'a>(&'a self, ctx: WorkflowContext<'a>) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send + 'a>> {
        Box::pin(async move {
            execute_pipeline(
                ctx.handle,
                ctx.run,
                ctx.branch_id,
                ctx.query,
                ctx.max_sources,
                ctx.traceparent,
            )
            .await
        })
    }
}

struct ImageBatchRunner;

impl WorkflowRunner for ImageBatchRunner {
    fn kind(&self) -> &'static str {
        WORKFLOW_KIND_IMAGE_BATCH
    }

    fn run<'a>(&'a self, ctx: WorkflowContext<'a>) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send + 'a>> {
        Box::pin(async move { image_batch::execute_image_batch(ctx.handle, ctx.run, ctx.branch_id).await })
    }
}

struct XhsCardRunner;

impl WorkflowRunner for XhsCardRunner {
    fn kind(&self) -> &'static str {
        WORKFLOW_KIND_XHS_CARD
    }

    fn run<'a>(&'a self, ctx: WorkflowContext<'a>) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send + 'a>> {
        Box::pin(async move { xhs_card::execute_xhs_card(ctx.handle, ctx.run, ctx.branch_id).await })
    }
}

/// Pluggable workflow registry dispatching runs by `workflow_kind`.
/// Adding a new domain workflow (e.g. `novel_chapter`) only requires implementing `WorkflowRunner`
/// and adding it here — budget enforcement, checkpoints, startup recovery, and event streaming are shared.
pub(crate) struct WorkflowRegistry {
    runners: Vec<Box<dyn WorkflowRunner>>,
}

impl WorkflowRegistry {
    pub(crate) fn default_registry() -> Self {
        Self {
            runners: vec![
                Box::new(IntelArticleRunner),
                Box::new(ImageBatchRunner),
                Box::new(XhsCardRunner),
            ],
        }
    }

    pub(crate) async fn dispatch(&self, ctx: WorkflowContext<'_>) -> Result<(), String> {
        let kind = parse_workflow_kind(&ctx.run.workflow_kind)?;
        let runner = self
            .runners
            .iter()
            .find(|r| r.kind() == kind)
            .ok_or_else(|| format!("未注册工作流执行器：{kind}"))?;
        runner.run(ctx).await
    }
}
