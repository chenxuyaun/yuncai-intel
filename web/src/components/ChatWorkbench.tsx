import { useEffect, useMemo, useRef, useState, type ReactNode } from 'react';
import {
  AlertTriangle,
  Check,
  CheckCircle2,
  Copy,
  Download,
  ExternalLink,
  ImageIcon,
  Loader2,
  Pencil,
  Plus,
  RefreshCw,
  Send,
  Settings,
  ShieldCheck,
  Sparkles,
  Square,
  Undo2,
  X,
} from 'lucide-react';
import { withQueryToken } from '../utils/apiAuth';
import { extractIllustrationId, splitMarkdownBlocks, type MarkdownBlock } from '../utils/markdownBlocks';
import { pickLatestAuditByAction } from '../utils/traceHelpers';
import { compileWeChatRichHtml, copyWeChatRichText, xhsTitleUnits } from '../utils/wechatHtml';
import { diagnoseWeChatError } from '../utils/wechatDiagnostics';
import type { RunSummary, RunTraceData } from '../types';

export interface SimpleChatMsg {
  id: string;
  role: 'user' | 'assistant';
  content: string;
  steps?: string[];
  actions?: { tool: string; ok: boolean; summary: string }[];
  showSendDraft?: boolean;
  approvalRunId?: string | null;
}

const TOOL_LABELS: Record<string, string> = {
  intel_command_overview: '查看任务列表',
  intel_get_run_trace: '查看当前内容',
  intel_preview_snapshot: '查看参考资料',
  intel_start_article: '开始写文章',
  intel_start_image_batch: '开始生成图片',
  intel_start_xhs_card: '开始做小红书图文',
  intel_fork_run: '换个角度重写',
  intel_revise_article: '按意见修改稿件',
  intel_edit_block: '局部改写段落',
  intel_undo_article: '撤回上一版',
  intel_update_article: '保存改稿',
  intel_derive_platform: '改写其他平台文案',
  intel_generate_cover: '生成封面图',
  intel_generate_illustration: '生成正文配图',
  intel_retry_run: '重新尝试',
  intel_cancel_run: '停止当前任务',
  intel_reject_draft: '退回重写',
  intel_get_policy: '查看偏好设置',
  intel_update_policy: '更新偏好设置',
  intel_update_writing_preferences: '记住写作习惯',
  intel_reset_policy: '恢复默认设置',
  intel_get_models: '查看可用模型',
  intel_update_role_bindings: '切换默认模型',
  intel_update_model_config: '调整模型参数',
};

const STATUS_ZH: Record<string, string> = {
  planned: '准备开始…',
  collecting: '正在查资料…',
  decomposing: '正在整理核对资料…',
  freezing: '正在锁定参考资料…',
  drafting: '正在写稿与复核…',
  expanding_prompt: '正在构思画面…',
  planning_cards: '正在策划文案与卡片…',
  generating_images: '正在生成图片…',
  awaiting_human_approval: '已准备好，等你确认',
  draft_pushed: '已存进微信草稿箱',
  completed: '已完成',
  rejected: '已退回',
  interrupted: '已停止，可重试',
  failed: '没完成，可重试',
};

const STARTERS = [
  '帮我写一篇关于 2026 AI 办公工具的公众号文章，并配好封面',
  '帮我做一套 3 张关于极简书房的小红书图文',
  '生成 2 张清爽科技风格的封面插画',
];

function isBusyStatus(status?: string): boolean {
  return [
    'planned',
    'collecting',
    'decomposing',
    'freezing',
    'drafting',
    'expanding_prompt',
    'planning_cards',
    'generating_images',
  ].includes(status ?? '');
}

function renderInlineMarkdown(text: string): ReactNode[] {
  const tokens = text.split(/(\*\*[^*]+\*\*|`[^`]+`|\[E\d+\])/g);
  return tokens.map((tok, idx) => {
    if (tok.startsWith('**') && tok.endsWith('**') && tok.length > 4) {
      return <strong key={idx}>{tok.slice(2, -2)}</strong>;
    }
    if (tok.startsWith('`') && tok.endsWith('`') && tok.length > 2) {
      return <code key={idx}>{tok.slice(1, -1)}</code>;
    }
    if (/^\[E\d+\]$/.test(tok)) {
      return (
        <sup key={idx} className="cw-cite-sup" title={`参考来源 ${tok.slice(1, -1)}`}>
          {tok.slice(1, -1)}
        </sup>
      );
    }
    return tok;
  });
}

function SafeArticleImg({ src, alt }: { src: string; alt: string }) {
  const [broken, setBroken] = useState(false);
  if (broken) {
    return (
      <div className="cw-img-fallback">
        <ImageIcon size={18} />
        <span>配图暂时无法加载（{alt}）</span>
      </div>
    );
  }
  return <img src={src} alt={alt} onError={() => setBroken(true)} />;
}

/** Block-aligned Markdown renderer supporting surgical per-paragraph tweaks & inline image regen. */
function ArticlePreview({
  markdown,
  selectedBlockIndex,
  patchingBlock,
  justUpdatedBlockIndex,
  regenBusyKey,
  onSelectBlock,
  onRegenIllustration,
}: {
  markdown: string;
  selectedBlockIndex: number | null;
  patchingBlock: { index: number; isImage: boolean } | null;
  justUpdatedBlockIndex: number | null;
  regenBusyKey: string | null;
  onSelectBlock: (block: MarkdownBlock) => void;
  onRegenIllustration: (imageId: string) => void;
}) {
  const blocks = useMemo(() => splitMarkdownBlocks(markdown), [markdown]);

  const renderBlockContent = (b: MarkdownBlock): ReactNode => {
    const t = b.raw.trim();
    if (b.kind === 'code') {
      const inner = t
        .replace(/^```[^\n]*\n?/, '')
        .replace(/\n?```$/, '');
      return (
        <pre className="cw-code-block">
          <code>{inner}</code>
        </pre>
      );
    }
    if (b.kind === 'image') {
      const m = t.match(/^!\[([^\]]*)\]\(([^)]+)\)$/);
      if (!m) return <p>{t}</p>;
      const alt = m[1] || '配图';
      const rawUrl = m[2];
      const src = rawUrl.startsWith('/') ? withQueryToken(rawUrl) : rawUrl;
      const illId = extractIllustrationId(rawUrl);
      const isRegen = Boolean(illId && regenBusyKey === `ill-${illId}`);
      return (
        <figure className="cw-figure">
          <div className="cw-img-stage">
            <SafeArticleImg src={src} alt={alt} />
            {illId && (
              <button
                type="button"
                className="cw-img-regen-btn cw-press"
                disabled={Boolean(regenBusyKey)}
                onClick={() => onRegenIllustration(illId)}
              >
                {isRegen ? <Loader2 size={12} className="cw-spin" /> : <RefreshCw size={12} />}
                {isRegen ? '重画中…' : '重画这张'}
              </button>
            )}
          </div>
          {alt && alt !== '正文配图' && <figcaption>{alt}</figcaption>}
        </figure>
      );
    }
    if (b.kind === 'heading') {
      if (t.startsWith('### ')) return <h3>{renderInlineMarkdown(t.slice(4))}</h3>;
      if (t.startsWith('## ')) return <h2>{renderInlineMarkdown(t.slice(3))}</h2>;
      return <h1>{renderInlineMarkdown(t.slice(2))}</h1>;
    }
    if (b.kind === 'hr') {
      return <hr className="cw-hr" />;
    }
    if (b.kind === 'quote') {
      const inner = b.raw
        .split('\n')
        .map((l) => l.trim().replace(/^>\s?/, ''))
        .join('\n');
      return <blockquote>{renderInlineMarkdown(inner)}</blockquote>;
    }
    if (b.kind === 'table') {
      const rows = b.raw
        .split('\n')
        .map((r) => r.trim())
        .filter((r) => r && !/^\|[\s:|-]+\|$/.test(r))
        .map((r) =>
          r
            .slice(1, r.endsWith('|') ? -1 : undefined)
            .split('|')
            .map((c) => c.trim())
        );
      if (rows.length === 0) return null;
      return (
        <div className="cw-table-wrap">
          <table>
            <thead>
              <tr>
                {rows[0].map((c, ci) => (
                  <th key={ci}>{renderInlineMarkdown(c)}</th>
                ))}
              </tr>
            </thead>
            <tbody>
              {rows.slice(1).map((r, ri) => (
                <tr key={ri}>
                  {r.map((c, ci) => (
                    <td key={ci}>{renderInlineMarkdown(c)}</td>
                  ))}
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      );
    }
    if (b.kind === 'list') {
      const items = b.raw
        .split('\n')
        .map((l) => l.trim())
        .filter(Boolean);
      const ordered = /^\d+\.\s+/.test(items[0] ?? '');
      const ListTag = ordered ? 'ol' : 'ul';
      return (
        <ListTag>
          {items.map((it, idx) => (
            <li key={idx}>
              {renderInlineMarkdown(it.replace(ordered ? /^\d+\.\s+/ : /^[-*]\s+/, ''))}
            </li>
          ))}
        </ListTag>
      );
    }
    return <p>{renderInlineMarkdown(b.raw)}</p>;
  };

  return (
    <article className="cw-article">
      {blocks.map((b) => {
        const editable = b.kind !== 'image' && b.kind !== 'hr';
        const isSel = selectedBlockIndex === b.index;
        const isPatching = patchingBlock?.index === b.index;
        const isFresh = justUpdatedBlockIndex === b.index;
        return (
          <div
            key={`${b.index}-${b.kind}`}
            className={`cw-block ${editable ? 'editable' : ''} ${isSel || isPatching ? 'selected' : ''} ${isFresh ? 'fresh' : ''}`}
          >
            {editable && (
              <button
                type="button"
                className="cw-block-edit-pill cw-press"
                disabled={Boolean(patchingBlock)}
                onClick={() => onSelectBlock(b)}
                title="只修改这一段，其余段落原样保留"
              >
                {isPatching ? (
                  <>
                    <Loader2 size={11} className="cw-spin" />
                    {patchingBlock.isImage ? '生图中…' : '改写中…'}
                  </>
                ) : (
                  <>
                    <Pencil size={11} /> {isSel ? '修改中' : '改这段'}
                  </>
                )}
              </button>
            )}
            {renderBlockContent(b)}
            {isPatching && (
              <div className="cw-block-busy-note">
                <Loader2 size={13} className="cw-spin" />
                <span>
                  {patchingBlock.isImage
                    ? '正在为这一段生成配图并插入下方（通常需要 20~40 秒）…'
                    : '正在按你的要求改写这一段…'}
                </span>
              </div>
            )}
          </div>
        );
      })}
    </article>
  );
}

function getPipelineSteps(kind: string, status: string, hasArticle: boolean) {
  if (kind === 'image_batch') {
    const order = ['expanding_prompt', 'generating_images'];
    const idx = Math.max(0, order.indexOf(status));
    return [
      { label: '构思画面描述', state: idx > 0 ? 'done' : 'active' },
      { label: '逐张生成图片', state: idx === 1 ? 'active' : 'pending' },
    ] as const;
  }
  if (kind === 'xhs_card') {
    const order = ['planning_cards', 'generating_images'];
    const idx = Math.max(0, order.indexOf(status));
    return [
      { label: '策划标题与卡片文案', state: idx > 0 ? 'done' : 'active' },
      { label: '生成 3:4 竖版套图', state: idx === 1 ? 'active' : 'pending' },
    ] as const;
  }
  const stageMap: Record<string, number> = {
    planned: 0,
    collecting: 0,
    decomposing: 1,
    freezing: 2,
    drafting: hasArticle ? 4 : 3,
  };
  const cur = stageMap[status] ?? 0;
  const labels = ['搜索公开资料', '核对可靠信源', '锁定参考依据', '撰写与自检润色', '自动配图收尾'];
  return labels.map((label, i) => ({
    label,
    state: i < cur ? 'done' : i === cur ? 'active' : 'pending',
  }));
}

interface Props {
  runs: RunSummary[];
  activeRunId: string | null;
  trace: RunTraceData | null;
  chatMsgs: SimpleChatMsg[];
  chatBusy: boolean;
  patchingBlock: { index: number; isImage: boolean } | null;
  actionBusy: boolean;
  revisionCount: number;
  regenBusyKey: string | null;
  coverRev: number;
  wechatPushError: string | null;
  onClearWechatError: () => void;
  onSelectRun: (id: string) => void;
  onNewChat: () => void;
  onSend: (text: string) => void;
  onPatchBlock: (blockIndex: number, instruction: string, excerpt?: string) => Promise<boolean>;
  onUndoArticle: () => void;
  onRegenCover: (prompt?: string) => void;
  onRegenIllustration: (imageId: string, prompt?: string) => void;
  onRegenStudioImage: (imageId: string, prompt?: string) => void;
  onFillStudioSlot: (index: number, caption?: string, prompt?: string) => void;
  onDeriveXhsCards: (sourceRunId: string, title: string) => void;
  onApproveDraft: () => Promise<boolean>;
  onCancel: (runId: string) => void;
  onRetry: (runId: string) => void;
  onOpenSettings: () => void;
  onNotice: (msg: string) => void;
}

export function ChatWorkbench({
  runs,
  activeRunId,
  trace,
  chatMsgs,
  chatBusy,
  patchingBlock,
  actionBusy,
  revisionCount,
  regenBusyKey,
  coverRev,
  wechatPushError,
  onClearWechatError,
  onSelectRun,
  onNewChat,
  onSend,
  onPatchBlock,
  onUndoArticle,
  onRegenCover,
  onRegenIllustration,
  onRegenStudioImage,
  onFillStudioSlot,
  onDeriveXhsCards,
  onApproveDraft,
  onCancel,
  onRetry,
  onOpenSettings,
  onNotice,
}: Props) {
  const [input, setInput] = useState('');
  const [coverOk, setCoverOk] = useState(false);
  const [copiedRich, setCopiedRich] = useState(false);
  const [reviewOpen, setReviewOpen] = useState(false);
  const [selectedBlock, setSelectedBlock] = useState<MarkdownBlock | null>(null);
  const [justUpdatedBlockIdx, setJustUpdatedBlockIdx] = useState<number | null>(null);
  const endRef = useRef<HTMLDivElement>(null);
  const composerRef = useRef<HTMLTextAreaElement>(null);

  useEffect(() => {
    endRef.current?.scrollIntoView({ behavior: 'smooth' });
  }, [chatMsgs, chatBusy]);

  useEffect(() => {
    setReviewOpen(false);
    setSelectedBlock(null);
    setJustUpdatedBlockIdx(null);
  }, [activeRunId]);

  const latestAuditSeq = trace?.audits?.[0]?.seq_id ?? 0;

  // Check whether the active article run has a cover image without flashing broken icons.
  useEffect(() => {
    if (!trace || trace.run.workflow_kind === 'image_batch' || trace.run.workflow_kind === 'xhs_card') {
      setCoverOk(false);
      return;
    }
    if (!trace.run.article) {
      setCoverOk(false);
      return;
    }
    let alive = true;
    const base = withQueryToken(`/api/v1/runs/${encodeURIComponent(trace.run.id)}/cover`);
    const url = `${base}${base.includes('?') ? '&' : '?'}v=${coverRev}-${latestAuditSeq}`;
    fetch(url, { method: 'GET' })
      .then((r) => {
        if (alive) setCoverOk(r.ok);
      })
      .catch(() => {
        if (alive) setCoverOk(false);
      });
    return () => {
      alive = false;
    };
  }, [trace?.run.id, trace?.run.article?.article_sha256, latestAuditSeq, coverRev]);

  const submit = async (preset?: string) => {
    const text = (preset ?? input).trim();
    if (!text || chatBusy) return;
    setInput('');
    if (selectedBlock && !preset) {
      const targetIdx = selectedBlock.index;
      const targetExcerpt = selectedBlock.raw;
      setSelectedBlock(null);
      const ok = await onPatchBlock(targetIdx, text, targetExcerpt);
      if (ok) {
        setJustUpdatedBlockIdx(targetIdx);
        window.setTimeout(() => setJustUpdatedBlockIdx(null), 2600);
      }
      return;
    }
    onSend(text);
  };

  const alignedTrace = trace && (!activeRunId || trace.run.id === activeRunId) ? trace : null;
  const fallbackSummary = activeRunId ? runs.find((r) => r.id === activeRunId) ?? null : null;
  const run = alignedTrace?.run;
  const displayStatus = run?.status ?? fallbackSummary?.status;
  const displayObjective = run?.objective ?? fallbackSummary?.objective ?? '';
  const kind = run?.workflow_kind ?? fallbackSummary?.workflow_kind ?? 'intel_article';
  const busyNow = isBusyStatus(displayStatus);
  const failed = displayStatus === 'failed' || displayStatus === 'interrupted';
  const artJson = run?.artifact_json as
    | {
        title?: string;
        body?: string;
        tags?: string[];
        images?: {
          image_id: string;
          index: number;
          caption?: string;
          prompt: string;
          content_type: string;
          bytes: number;
          preview_url: string;
        }[];
        failures?: {
          index: number;
          caption?: string;
          prompt?: string;
          error: string;
        }[];
      }
    | null
    | undefined;
  const studioImages = Array.isArray(artJson?.images) ? artJson!.images! : [];
  const studioFailures = Array.isArray(artJson?.failures) ? artJson!.failures! : [];
  const hasPartialFailures = !busyNow && (kind === 'xhs_card' || kind === 'image_batch') && studioFailures.length > 0;
  const totalExpectedSlots = studioImages.length + studioFailures.length;
  const studioSlots = useMemo(() => {
    const items: (
      | { kind: 'ok'; index: number; img: (typeof studioImages)[number] }
      | { kind: 'fail'; index: number; fail: (typeof studioFailures)[number] }
    )[] = [
      ...studioImages.map((img) => ({ kind: 'ok' as const, index: img.index, img })),
      ...studioFailures.map((fail) => ({ kind: 'fail' as const, index: fail.index, fail })),
    ];
    items.sort((a, b) => a.index - b.index);
    return items;
  }, [studioImages, studioFailures]);

  const compiledArticle = useMemo(
    () => (run?.article ? compileWeChatRichHtml(run.article.markdown) : null),
    [run?.article]
  );

  const latestVerify = useMemo(() => {
    const audit = pickLatestAuditByAction(alignedTrace?.audits, 'verify_review_completed');
    if (!audit?.payload) return null;
    const p = audit.payload as {
      verdict?: string;
      issue_count?: number;
      summary?: string;
      issues?: { type?: string; excerpt?: string; reason?: string }[];
    };
    return p;
  }, [alignedTrace?.audits]);

  const wechatDiag = useMemo(
    () => (wechatPushError ? diagnoseWeChatError(wechatPushError) : null),
    [wechatPushError]
  );

  const discoveredSources = useMemo(() => {
    if (!alignedTrace) return [];
    if (alignedTrace.documents.length > 0) {
      return alignedTrace.documents.slice(0, 6).map((d) => ({
        id: d.id,
        title: d.title || d.canonical_url,
        url: d.canonical_url,
        host: d.site_name || (() => {
          try {
            return new URL(d.canonical_url).hostname;
          } catch {
            return '';
          }
        })(),
      }));
    }
    return alignedTrace.snapshots.slice(0, 6).map((s) => ({
      id: s.id,
      title: s.canonical_url,
      url: s.canonical_url,
      host: (() => {
        try {
          return new URL(s.canonical_url).hostname;
        } catch {
          return '';
        }
      })(),
    }));
  }, [alignedTrace]);

  const handleCopyWeChatRich = async () => {
    if (!run?.article) return;
    try {
      const res = await copyWeChatRichText(run.article.markdown, run.evidence_bundle?.items);
      setCopiedRich(true);
      window.setTimeout(() => setCopiedRich(false), 2400);
      if (res.localImages.length > 0 || coverOk) {
        onNotice('已复制公众号排版（参考来源已整理到文末），配图可点「下载配图」拖入编辑器');
      } else {
        onNotice('已复制公众号排版（参考来源已整理到文末），直接去公众号编辑器 Ctrl+V 即可');
      }
    } catch {
      void navigator.clipboard.writeText(run.article.markdown);
      onNotice('已复制正文文本');
    }
  };

  const handleDownloadAllStudioImages = () => {
    if (studioImages.length === 0) return;
    studioImages.forEach((img, idx) => {
      const src = withQueryToken(img.preview_url);
      const ext = img.content_type.split('/')[1] || 'png';
      window.setTimeout(() => {
        triggerDownloadUrl(src, `${kind === 'xhs_card' ? 'xhs' : 'img'}-${String(img.index).padStart(2, '0')}.${ext}`);
      }, idx * 260);
    });
    onNotice(`正在依次下载全部 ${studioImages.length} 张图片`);
  };

  const uniqueReferences = useMemo(() => {
    const items = run?.evidence_bundle?.items ?? [];
    const seen = new Set<string>();
    return items.filter((it) => {
      if (!it.canonical_url || seen.has(it.canonical_url)) return false;
      seen.add(it.canonical_url);
      return true;
    });
  }, [run?.evidence_bundle?.items]);

  const xhsTitleCount = artJson?.title ? xhsTitleUnits(artJson.title) : 0;

  const contextualPrompts = useMemo(() => {
    if (kind === 'intel_article') {
      return [
        '给这篇文章换 3 个更抓人的公众号标题',
        '把这篇定稿长文拆成 3 张小红书图文',
        '记住：以后写文章禁用「综上所述」，行文克制客观',
      ];
    }
    if (kind === 'xhs_card') {
      return [
        '把小红书正文改得更口语自然一点',
        '再帮我拟 3 个不超过 20 字的小红书爆款标题',
      ];
    }
    return ['换一种更柔和极简的色调重新做 2 张图'];
  }, [kind]);

  const triggerDownloadUrl = (url: string, filename: string) => {
    const a = document.createElement('a');
    a.href = url;
    a.download = filename;
    document.body.appendChild(a);
    a.click();
    document.body.removeChild(a);
  };

  const handleDownloadArticleImages = () => {
    if (!run) return;
    let count = 0;
    if (coverOk) {
      triggerDownloadUrl(
        withQueryToken(`/api/v1/runs/${encodeURIComponent(run.id)}/cover`),
        `00-cover.png`
      );
      count++;
    }
    const locals = compiledArticle?.localImages ?? [];
    locals.forEach((im, idx) => {
      const resolved = im.url.startsWith('/') ? withQueryToken(im.url) : im.url;
      window.setTimeout(() => {
        triggerDownloadUrl(resolved, `${String(idx + 1).padStart(2, '0')}-figure.png`);
      }, (idx + 1) * 260);
      count++;
    });
    if (count > 0) {
      onNotice(`正在下载 ${count} 张配图，下载后直接拖进公众号编辑器即可`);
    }
  };

  const downloadText = (filename: string, text: string) => {
    const blob = new Blob([text], { type: 'text/markdown;charset=utf-8' });
    const a = document.createElement('a');
    a.href = URL.createObjectURL(blob);
    a.download = filename;
    a.click();
    URL.revokeObjectURL(a.href);
  };

  const handleConfirmPushDraft = async () => {
    const ok = await onApproveDraft();
    if (ok) {
      setReviewOpen(false);
    } else {
      setReviewOpen(false);
    }
  };

  const totalArticleImages = (coverOk ? 1 : 0) + (compiledArticle?.localImages.length ?? 0);
  const progressSteps = displayStatus ? getPipelineSteps(kind, displayStatus, Boolean(run?.article)) : [];
  const totalTokens = (run?.usage.input_tokens ?? 0) + (run?.usage.output_tokens ?? 0);

  return (
    <div className="cw-shell">
      <header className="cw-topbar">
        <div className="cw-brand">
          <div className="brand-mark">
            <Sparkles size={15} color="#FFFFFF" />
          </div>
          <strong>云说</strong>
          {runs.length > 0 && (
            <select
              className="cw-run-select"
              value={activeRunId ?? ''}
              onChange={(e) => onSelectRun(e.target.value)}
              aria-label="切换历史内容"
            >
              {runs.map((r) => {
                const kindTag =
                  r.workflow_kind === 'xhs_card'
                    ? '小红书'
                    : r.workflow_kind === 'image_batch'
                      ? '生图'
                      : '公众号';
                const label =
                  r.article?.title ||
                  (typeof r.artifact_json?.title === 'string' && r.artifact_json.title) ||
                  r.objective;
                return (
                  <option key={r.id} value={r.id}>
                    [{kindTag}] {label.slice(0, 22)} · {STATUS_ZH[r.status] ?? r.status}
                  </option>
                );
              })}
            </select>
          )}
        </div>

        <div className="cw-top-actions">
          <button type="button" className="tool-btn cw-press" onClick={onNewChat}>
            <Plus size={14} /> 新对话
          </button>
          <button
            type="button"
            className="icon-btn cw-press"
            title="模型、微信与高级设置"
            onClick={onOpenSettings}
          >
            <Settings size={16} />
          </button>
        </div>
      </header>

      <main className="cw-body">
        {/* Left: Calm Conversation Panel */}
        <section className="cw-chat-col" aria-label="对话操作区">
          <div className="cw-messages">
            {chatMsgs.length === 0 ? (
              run || fallbackSummary ? (
                <div className="cw-welcome">
                  <h1>正在查看这份成品</h1>
                  <p>
                    《{(run?.article?.title || artJson?.title || displayObjective).slice(0, 36)}》——你可以直接在下方说要怎么微调，点右侧段落「改这段」，或点右上角「新对话」开启新创作。
                  </p>
                  <div className="cw-starters">
                    {contextualPrompts.map((s) => (
                      <button
                        key={s}
                        type="button"
                        className="cw-starter-btn cw-press"
                        onClick={() => void submit(s)}
                      >
                        {s}
                      </button>
                    ))}
                  </div>
                </div>
              ) : (
                <div className="cw-welcome">
                  <h1>今天想做什么？</h1>
                  <p>
                    直接用大白话告诉我，查资料、写文章、配图、改稿我直接开始做；过程全程透明，随时能喊停，定稿后一键复制排版或存进草稿箱。
                  </p>
                  <div className="cw-starters">
                    {STARTERS.map((s) => (
                      <button
                        key={s}
                        type="button"
                        className="cw-starter-btn cw-press"
                        onClick={() => void submit(s)}
                      >
                        {s}
                      </button>
                    ))}
                  </div>
                </div>
              )
            ) : (
              chatMsgs.map((m) => (
                <div key={m.id} className={`cw-bubble ${m.role}`}>
                  {m.actions && m.actions.length > 0 && (
                    <div className="cw-action-list">
                      {m.actions.map((a, idx) => (
                        <div key={idx} className={`cw-action-chip ${a.ok ? 'ok' : 'err'}`}>
                          <Check size={12} />
                          <span>{TOOL_LABELS[a.tool] ?? a.summary}</span>
                        </div>
                      ))}
                    </div>
                  )}
                  <div className="cw-bubble-text">
                    {m.content
                      ? renderInlineMarkdown(m.content)
                      : chatBusy && m.role === 'assistant'
                        ? (
                          <span className="cw-thinking">
                            <Loader2 size={14} className="cw-spin" />
                            {m.steps?.[m.steps.length - 1] || '正在处理…'}
                          </span>
                        )
                        : ''}
                  </div>
                  {m.showSendDraft && (
                    <div className="cw-inline-cta-row">
                      <button
                        type="button"
                        className="btn-blue cw-press"
                        style={{ height: 32 }}
                        disabled={actionBusy}
                        onClick={() => setReviewOpen(true)}
                      >
                        核对并存进草稿箱
                      </button>
                      <button
                        type="button"
                        className="tool-btn cw-press"
                        style={{ height: 32 }}
                        onClick={() => void handleCopyWeChatRich()}
                      >
                        直接复制公众号排版
                      </button>
                    </div>
                  )}
                </div>
              ))
            )}
            <div ref={endRef} />
          </div>

          <div className="cw-composer-wrap">
            {selectedBlock && (
              <div className="cw-target-chip">
                <Pencil size={12} color="#1D4ED8" />
                <span>
                  正在局部修改第 <strong className="tabular">{selectedBlock.index + 1}</strong> 段：「
                  {selectedBlock.raw.replace(/\s+/g, ' ').slice(0, 26)}
                  {selectedBlock.raw.length > 26 ? '…' : ''}」
                </span>
                <button
                  type="button"
                  aria-label="取消局部修改"
                  onClick={() => setSelectedBlock(null)}
                >
                  <X size={13} />
                </button>
              </div>
            )}
            <div className={`cw-composer ${selectedBlock ? 'targeting' : ''}`}>
              <textarea
                ref={composerRef}
                rows={2}
                value={input}
                onChange={(e) => setInput(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === 'Enter' && !e.shiftKey) {
                    e.preventDefault();
                    void submit();
                  }
                }}
                placeholder={
                  selectedBlock
                    ? '告诉我这段想怎么改（例如：改得更口语锐利一点 / 精简成两句话），其余段落完全不动…'
                    : '说一句话就行：写篇文章、配张封面、把标题改轻松点、做套小红书，或说「停一下」…'
                }
              />
              <button
                type="button"
                className="btn-blue cw-send-btn cw-press"
                disabled={chatBusy || !input.trim()}
                onClick={() => void submit()}
              >
                {chatBusy ? (
                  <>
                    <Loader2 size={14} className="cw-spin" /> 处理中…
                  </>
                ) : (
                  <>
                    <Send size={14} /> {selectedBlock ? '仅改这段' : '发送'}
                  </>
                )}
              </button>
            </div>
          </div>
        </section>

        {/* Right: Clean Artifact Preview */}
        <section className="cw-preview-col" aria-label="成品预览">
          {!run ? (
            !fallbackSummary ? (
              <div className="cw-empty-preview">
                <ImageIcon size={28} strokeWidth={1.5} />
                <p>在左边说说你想做什么，过程和成品都会实时呈现在这里</p>
              </div>
            ) : (
              <div className="cw-preview-card">
                <div className="cw-preview-head">
                  <div className="cw-head-status">
                    <span className={`cw-status ${failed ? 'err' : busyNow ? 'busy' : 'ok'}`}>
                      {busyNow && <Loader2 size={12} className="cw-spin" />}
                      {STATUS_ZH[fallbackSummary.status] ?? fallbackSummary.status}
                    </span>
                    {busyNow && (
                      <button
                        type="button"
                        className="cw-stop-btn cw-press"
                        disabled={actionBusy}
                        onClick={() => onCancel(fallbackSummary.id)}
                      >
                        <Square size={11} fill="currentColor" /> 停止任务
                      </button>
                    )}
                  </div>
                </div>
                <div className="cw-preview-scroll">
                  <div className="cw-live-card">
                    <div className="cw-live-head">
                      <div>
                        <h3>{STATUS_ZH[fallbackSummary.status] ?? '正在同步进度…'}</h3>
                        <p>主题：{displayObjective}</p>
                      </div>
                    </div>
                    {progressSteps.length > 0 && (
                      <div className="cw-step-rail">
                        {progressSteps.map((s, idx) => (
                          <div key={s.label} className={`cw-step-item ${s.state}`}>
                            <span className="cw-step-dot">
                              {s.state === 'done' ? (
                                <Check size={11} />
                              ) : s.state === 'active' ? (
                                <Loader2 size={11} className="cw-spin" />
                              ) : (
                                <span className="tabular">{idx + 1}</span>
                              )}
                            </span>
                            <span>{s.label}</span>
                          </div>
                        ))}
                      </div>
                    )}
                  </div>
                </div>
              </div>
            )
          ) : (
            <div className="cw-preview-card">
              <div className="cw-preview-head">
                <div className="cw-head-status">
                  <span
                    className={`cw-status ${
                      failed ? 'err' : busyNow ? 'busy' : hasPartialFailures ? 'warn' : 'ok'
                    }`}
                  >
                    {busyNow && <Loader2 size={12} className="cw-spin" />}
                    {hasPartialFailures
                      ? `部分完成（${studioImages.length}/${totalExpectedSlots} 张）`
                      : (STATUS_ZH[run.status] ?? run.status)}
                  </span>
                  {busyNow && (
                    <button
                      type="button"
                      className="cw-stop-btn cw-press"
                      disabled={actionBusy}
                      onClick={() => onCancel(run.id)}
                    >
                      <Square size={11} fill="currentColor" /> 停止任务
                    </button>
                  )}
                </div>

                <div className="cw-preview-actions">
                  {kind === 'intel_article' && run.article && (
                    <>
                      {revisionCount > 0 && !busyNow && (
                        <button
                          type="button"
                          className="tool-btn cw-press"
                          disabled={actionBusy}
                          onClick={onUndoArticle}
                          title={`可撤回最近 ${revisionCount} 次改动`}
                        >
                          <Undo2 size={13} /> 撤回上一版
                        </button>
                      )}
                      <button
                        type="button"
                        className="btn-blue cw-press"
                        onClick={() => void handleCopyWeChatRich()}
                      >
                        {copiedRich ? <Check size={13} /> : <Copy size={13} />}
                        {copiedRich ? '已复制排版' : '复制公众号排版'}
                      </button>
                      {!coverOk && !busyNow && (
                        <button
                          type="button"
                          className="tool-btn cw-press"
                          disabled={Boolean(regenBusyKey)}
                          onClick={() => onRegenCover()}
                        >
                          {regenBusyKey === 'cover' ? (
                            <Loader2 size={13} className="cw-spin" />
                          ) : (
                            <ImageIcon size={13} />
                          )}
                          {regenBusyKey === 'cover' ? '配封面中…' : '配封面'}
                        </button>
                      )}
                      {totalArticleImages > 0 && (
                        <button
                          type="button"
                          className="tool-btn cw-press"
                          onClick={handleDownloadArticleImages}
                        >
                          <Download size={13} /> 下载配图 ({totalArticleImages})
                        </button>
                      )}
                      <button
                        type="button"
                        className="tool-btn cw-press"
                        disabled={actionBusy || busyNow}
                        onClick={() => onDeriveXhsCards(run.id, run.article!.title)}
                        title="基于这篇定稿长文一键拆成 3 张 3:4 小红书套图"
                      >
                        <Sparkles size={13} /> 转小红书
                      </button>
                      <button
                        type="button"
                        className="tool-btn cw-press"
                        disabled={actionBusy || busyNow}
                        onClick={() => {
                          onClearWechatError();
                          setReviewOpen(true);
                        }}
                      >
                        {run.status === 'draft_pushed' ? '再存草稿箱' : '存微信草稿箱'}
                      </button>
                      <button
                        type="button"
                        className="icon-btn cw-press"
                        title="下载 Markdown 源文件"
                        onClick={() =>
                          downloadText(`${run.article!.title || 'article'}.md`, run.article!.markdown)
                        }
                      >
                        <Download size={14} />
                      </button>
                    </>
                  )}
                  {kind === 'xhs_card' && artJson?.title && (
                    <button
                      type="button"
                      className="btn-blue cw-press"
                      onClick={() => {
                        const tags = (artJson.tags ?? [])
                          .map((t) => (t.startsWith('#') ? t : `#${t}`))
                          .join(' ');
                        void navigator.clipboard.writeText(
                          `${artJson.title}\n\n${artJson.body ?? ''}\n\n${tags}`.trim()
                        );
                        onNotice('已复制整套小红书文案');
                      }}
                    >
                      <Copy size={13} /> 复制整套文案
                    </button>
                  )}
                  {(kind === 'xhs_card' || kind === 'image_batch') && studioImages.length > 1 && (
                    <button
                      type="button"
                      className="tool-btn cw-press"
                      onClick={handleDownloadAllStudioImages}
                    >
                      <Download size={13} /> 下载全部图片 ({studioImages.length})
                    </button>
                  )}
                  {failed && (
                    <button
                      type="button"
                      className="btn-blue cw-press"
                      disabled={actionBusy}
                      onClick={() => onRetry(run.id)}
                    >
                      <RefreshCw size={13} /> 再试一次
                    </button>
                  )}
                </div>
              </div>

              <div className="cw-preview-scroll">
                {/* Actionable WeChat push diagnostic card (never leaves user stuck on 40164 / 48001) */}
                {wechatDiag && (
                  <div className="cw-diag-card" role="alert">
                    <div className="cw-diag-head">
                      <AlertTriangle size={16} color="#B45309" />
                      <strong>{wechatDiag.title}</strong>
                      {wechatDiag.code && <span className="cw-diag-code">错误码 {wechatDiag.code}</span>}
                      <button
                        type="button"
                        className="cw-diag-close"
                        aria-label="收起提示"
                        onClick={onClearWechatError}
                      >
                        <X size={14} />
                      </button>
                    </div>
                    <p className="cw-diag-summary">{wechatDiag.summary}</p>
                    <ol className="cw-diag-steps">
                      {wechatDiag.steps.map((st, idx) => (
                        <li key={idx}>{st}</li>
                      ))}
                    </ol>
                    <div className="cw-diag-actions">
                      {wechatDiag.recommendRichCopy && run.article && (
                        <button
                          type="button"
                          className="btn-blue cw-press"
                          onClick={() => void handleCopyWeChatRich()}
                        >
                          <Copy size={13} /> 一键复制公众号排版（免白名单）
                        </button>
                      )}
                      {wechatDiag.detectedIp && (
                        <button
                          type="button"
                          className="tool-btn cw-press"
                          onClick={() => {
                            void navigator.clipboard.writeText(wechatDiag.detectedIp!);
                            onNotice(`已复制当前出口 IP：${wechatDiag.detectedIp}`);
                          }}
                        >
                          <Copy size={13} /> 复制 IP：{wechatDiag.detectedIp}
                        </button>
                      )}
                      {wechatDiag.recommendSettings && (
                        <button
                          type="button"
                          className="tool-btn cw-press"
                          onClick={onOpenSettings}
                        >
                          <Settings size={13} /> 去检查设置
                        </button>
                      )}
                    </div>
                  </div>
                )}

                {failed && (
                  <div className="cw-error-box">
                    <strong>{run.status === 'interrupted' ? '任务已停止' : '这次没能完成'}</strong>
                    <p>{run.error || '遇到一点意外，可以点右上角「再试一次」。'}</p>
                  </div>
                )}

                {/* Transparent Live Progress Card (while busy and article not yet shown) */}
                {busyNow && (kind === 'intel_article' ? !run.article : studioImages.length === 0) && (
                  <div className="cw-live-card">
                    <div className="cw-live-head">
                      <div>
                        <h3>{STATUS_ZH[run.status] ?? '正在制作…'}</h3>
                        <p>主题：{run.objective}</p>
                      </div>
                      <button
                        type="button"
                        className="cw-stop-btn cw-press"
                        disabled={actionBusy}
                        onClick={() => onCancel(run.id)}
                      >
                        <Square size={11} fill="currentColor" /> 先停一下
                      </button>
                    </div>

                    <div className="cw-step-rail">
                      {progressSteps.map((s, idx) => (
                        <div key={s.label} className={`cw-step-item ${s.state}`}>
                          <span className="cw-step-dot">
                            {s.state === 'done' ? (
                              <Check size={11} />
                            ) : s.state === 'active' ? (
                              <Loader2 size={11} className="cw-spin" />
                            ) : (
                              <span className="tabular">{idx + 1}</span>
                            )}
                          </span>
                          <span>{s.label}</span>
                        </div>
                      ))}
                    </div>

                    {kind === 'intel_article' && (discoveredSources.length > 0 || (alignedTrace?.counts.verified_claims ?? 0) > 0) && (
                      <div className="cw-sources-box">
                        <div className="cw-sources-head tabular">
                          <span>已查到的参考资料</span>
                          <span>
                            {alignedTrace?.counts.snapshots ?? discoveredSources.length} 篇网页
                            {(alignedTrace?.counts.verified_claims ?? 0) > 0
                              ? ` · 已核对 ${alignedTrace!.counts.verified_claims} 条依据`
                              : ''}
                          </span>
                        </div>
                        <ul className="cw-sources-list">
                          {discoveredSources.map((src) => (
                            <li key={src.id}>
                              <a href={src.url} target="_blank" rel="noreferrer">
                                <span className="cw-source-title">{src.title}</span>
                                {src.host && <span className="cw-source-host">{src.host}</span>}
                                <ExternalLink size={11} />
                              </a>
                            </li>
                          ))}
                        </ul>
                      </div>
                    )}

                    {alignedTrace && alignedTrace.checkpoints.length > 0 && (
                      <div className="cw-live-log">
                        {alignedTrace.checkpoints.slice(-3).map((cp) => (
                          <div key={cp.id} className="cw-live-log-row">
                            <CheckCircle2 size={12} color="#16A34A" />
                            <span>{cp.summary}</span>
                          </div>
                        ))}
                      </div>
                    )}
                  </div>
                )}

                {kind === 'intel_article' &&
                  (run.article ? (
                    <div className="cw-doc-sheet">
                      {busyNow && (
                        <div className="cw-slim-busy">
                          <Loader2 size={13} className="cw-spin" />
                          <span>初稿已就绪，正在后台做最后润色与配图（可随时点上方「停止任务」保留当前版本）</span>
                        </div>
                      )}
                      {coverOk && (
                        <div className="cw-img-stage cw-cover-stage">
                          <img
                            className="cw-cover-img"
                            src={`${withQueryToken(`/api/v1/runs/${encodeURIComponent(run.id)}/cover`)}${
                              withQueryToken(`/api/v1/runs/${encodeURIComponent(run.id)}/cover`).includes('?')
                                ? '&'
                                : '?'
                            }v=${coverRev}-${latestAuditSeq}`}
                            alt="文章封面"
                          />
                          <button
                            type="button"
                            className="cw-img-regen-btn cw-press"
                            disabled={Boolean(regenBusyKey)}
                            onClick={() => onRegenCover()}
                          >
                            {regenBusyKey === 'cover' ? (
                              <Loader2 size={12} className="cw-spin" />
                            ) : (
                              <RefreshCw size={12} />
                            )}
                            {regenBusyKey === 'cover' ? '重画封面中…' : '重画封面'}
                          </button>
                        </div>
                      )}
                      <ArticlePreview
                        markdown={run.article.markdown}
                        selectedBlockIndex={selectedBlock?.index ?? null}
                        patchingBlock={patchingBlock}
                        justUpdatedBlockIndex={justUpdatedBlockIdx}
                        regenBusyKey={regenBusyKey}
                        onSelectBlock={(blk) => {
                          setSelectedBlock((cur) => (cur?.index === blk.index ? null : blk));
                          window.setTimeout(() => composerRef.current?.focus(), 40);
                        }}
                        onRegenIllustration={(illId) => onRegenIllustration(illId)}
                      />

                      {/* Collapsible verified reference list so readers/authors can check every claim */}
                      {uniqueReferences.length > 0 && (
                        <details className="cw-refs-card">
                          <summary className="tabular">
                            参考来源（{uniqueReferences.length} 篇已核验网页，复制公众号排版时会自动整理至文末）
                          </summary>
                          <ul>
                            {uniqueReferences.map((ev) => (
                              <li key={ev.ref_code}>
                                <span className="cw-cite-sup">{ev.ref_code}</span>
                                <a href={ev.canonical_url} target="_blank" rel="noreferrer">
                                  {ev.source_title || ev.canonical_url}
                                  <ExternalLink size={11} />
                                </a>
                              </li>
                            ))}
                          </ul>
                        </details>
                      )}

                      {/* Honest lightweight usage summary */}
                      {totalTokens > 0 && (
                        <footer className="cw-usage-foot tabular">
                          <span>
                            本次消耗：输入 {run.usage.input_tokens.toLocaleString()} / 输出{' '}
                            {run.usage.output_tokens.toLocaleString()} tokens
                          </span>
                          <span>
                            {run.usage.cost_usd > 0
                              ? `估算费用 $${run.usage.cost_usd.toFixed(4)}`
                              : '模型未配置单价（未定价）'}
                          </span>
                        </footer>
                      )}
                    </div>
                  ) : !busyNow && !failed ? (
                    <div className="cw-empty-preview">
                      <p>暂无正文内容</p>
                    </div>
                  ) : null)}

                {(kind === 'image_batch' || kind === 'xhs_card') && (
                  <div className="cw-studio-sheet">
                    {busyNow && studioImages.length > 0 && (
                      <div className="cw-slim-busy tabular">
                        <Loader2 size={13} className="cw-spin" />
                        <span>已生成 {studioImages.length} 张，正在继续生成剩余图片（可随时停止并保留已生成成果）</span>
                      </div>
                    )}
                    {kind === 'xhs_card' && artJson?.title && (
                      <div className="cw-xhs-copy">
                        <div className="cw-xhs-title-row">
                          <h2>{artJson.title}</h2>
                          <span
                            className={`cw-xhs-count tabular ${xhsTitleCount <= 20 ? 'ok' : 'warn'}`}
                            title="小红书标题上限 20 字（中文算 1，英文数字算 0.5）"
                          >
                            标题 {Number.isInteger(xhsTitleCount) ? xhsTitleCount : xhsTitleCount.toFixed(1)}/20 字
                          </span>
                        </div>
                        {artJson.body && <p>{artJson.body}</p>}
                        {Array.isArray(artJson.tags) && artJson.tags.length > 0 && (
                          <div className="cw-tags">
                            {artJson.tags.map((t) => (
                              <span key={t}>#{t.replace(/^#/, '')}</span>
                            ))}
                          </div>
                        )}
                      </div>
                    )}
                    {hasPartialFailures && (
                      <div className="cw-partial-banner">
                        <AlertTriangle size={15} color="#B45309" />
                        <span>
                          已保留成功生成的 {studioImages.length} 张图片；有 {studioFailures.length}{' '}
                          张因生图接口超时没画出来，可以直接在下方点「补画这张」，不用重跑整套。
                        </span>
                      </div>
                    )}
                    {studioSlots.length > 0 && (
                      <div className={`cw-img-grid ${kind === 'xhs_card' ? 'portrait' : ''}`}>
                        {studioSlots.map((slot) => {
                          if (slot.kind === 'fail') {
                            const f = slot.fail;
                            const isFilling = regenBusyKey === `fill-${f.index}`;
                            const timedOut = /timed out|timeout/i.test(f.error);
                            return (
                              <div key={`fail-${f.index}`} className="cw-img-card cw-img-missing">
                                <div className="cw-img-missing-body">
                                  <AlertTriangle size={22} color="#D97706" />
                                  <strong>
                                    {f.index === 1 && kind === 'xhs_card'
                                      ? '第 1 张（封面）未生成'
                                      : `第 ${f.index} 张未生成`}
                                  </strong>
                                  <p>
                                    {timedOut
                                      ? '刚才生图接口超时了，其余图片已完好保留。'
                                      : '刚才这张出图遇到波动，其余图片已完好保留。'}
                                  </p>
                                  <button
                                    type="button"
                                    className="btn-blue cw-press"
                                    style={{ height: 32, padding: '0 14px' }}
                                    disabled={Boolean(regenBusyKey)}
                                    onClick={() => onFillStudioSlot(f.index, f.caption, f.prompt)}
                                  >
                                    {isFilling ? (
                                      <Loader2 size={13} className="cw-spin" />
                                    ) : (
                                      <RefreshCw size={13} />
                                    )}
                                    {isFilling ? '正在补画…' : '补画这张'}
                                  </button>
                                </div>
                              </div>
                            );
                          }
                          const img = slot.img;
                          const src = withQueryToken(img.preview_url);
                          const isRegen = regenBusyKey === `studio-${img.image_id}`;
                          return (
                            <div key={img.image_id} className="cw-img-card">
                              <a href={src} target="_blank" rel="noreferrer">
                                <img src={src} alt={img.caption || img.prompt} />
                              </a>
                              <div className="cw-img-foot">
                                <span>{img.caption || `第 ${img.index} 张`}</span>
                                <div className="cw-img-foot-actions">
                                  <button
                                    type="button"
                                    className="cw-mini-link cw-press"
                                    disabled={Boolean(regenBusyKey)}
                                    onClick={() => onRegenStudioImage(img.image_id)}
                                  >
                                    {isRegen ? (
                                      <Loader2 size={12} className="cw-spin" />
                                    ) : (
                                      <RefreshCw size={12} />
                                    )}
                                    {isRegen ? '重画中' : '重画'}
                                  </button>
                                  <a
                                    href={src}
                                    download={`${kind === 'xhs_card' ? 'xhs' : 'img'}-${img.index}.${
                                      img.content_type.split('/')[1] || 'png'
                                    }`}
                                  >
                                    <Download size={13} /> 下载
                                  </a>
                                </div>
                              </div>
                            </div>
                          );
                        })}
                      </div>
                    )}
                  </div>
                )}
              </div>
            </div>
          )}
        </section>
      </main>

      {/* Anti-Rubber-Stamp Human Final Review Card before WeChat Draft Push */}
      {reviewOpen && run?.article && (
        <div className="modal-backdrop" onClick={() => !actionBusy && setReviewOpen(false)}>
          <div className="cw-review-modal" onClick={(e) => e.stopPropagation()} role="dialog" aria-modal="true" aria-label="存入微信草稿箱前核对">
            <div className="cw-review-head">
              <div>
                <h2>存入微信草稿箱前最后核对</h2>
                <p>最终确认权一直在你手里；本操作仅写入公众号草稿箱，绝不会自动群发。</p>
              </div>
              <button
                type="button"
                className="icon-btn"
                aria-label="关闭"
                onClick={() => !actionBusy && setReviewOpen(false)}
              >
                <X size={16} />
              </button>
            </div>

            <div className="cw-review-body">
              <div className="cw-review-meta">
                <div className="cw-review-title">{run.article.title}</div>
                <div className="cw-review-sub tabular">
                  <span>约 {run.article.markdown.length} 字</span>
                  <span>·</span>
                  <span>{coverOk ? '已配自定义封面' : '使用默认封面'}</span>
                  <span>·</span>
                  <span>
                    {run.usage.cost_usd > 0
                      ? `本次约 $${run.usage.cost_usd.toFixed(4)}`
                      : `已用 ${totalTokens.toLocaleString()} tokens（未定价）`}
                  </span>
                </div>
              </div>

              {coverOk && (
                <img
                  className="cw-review-cover"
                  src={`${withQueryToken(`/api/v1/runs/${encodeURIComponent(run.id)}/cover`)}${
                    withQueryToken(`/api/v1/runs/${encodeURIComponent(run.id)}/cover`).includes('?')
                      ? '&'
                      : '?'
                  }v=${coverRev}-${latestAuditSeq}`}
                  alt="即将上传的封面预览"
                />
              )}

              {latestVerify && (
                <div
                  className={`cw-review-verify ${
                    latestVerify.verdict === 'pass' && (latestVerify.issue_count ?? 0) === 0 ? 'ok' : 'warn'
                  }`}
                >
                  <div className="cw-review-verify-head">
                    <strong>
                      {latestVerify.verdict === 'pass' && (latestVerify.issue_count ?? 0) === 0
                        ? '自检通过，未发现明显问题'
                        : `自检提醒（${latestVerify.issue_count ?? latestVerify.issues?.length ?? 0} 处建议留意）`}
                    </strong>
                  </div>
                  {latestVerify.summary && <p>{latestVerify.summary}</p>}
                  {Array.isArray(latestVerify.issues) && latestVerify.issues.length > 0 && (
                    <ul>
                      {latestVerify.issues.slice(0, 4).map((it, idx) => (
                        <li key={idx}>
                          {it.excerpt ? `「${it.excerpt.slice(0, 32)}」：` : ''}
                          {it.reason}
                        </li>
                      ))}
                    </ul>
                  )}
                </div>
              )}

              <div className="cw-review-safety">
                <ShieldCheck size={15} color="#15803D" />
                <span>安全保证：仅调用微信草稿箱保存接口，无群发权限；内容改动后需重新核对。</span>
              </div>
            </div>

            <div className="cw-review-foot">
              <button
                type="button"
                className="tool-btn cw-press"
                style={{ flex: 1, justifyContent: 'center', height: 38 }}
                disabled={actionBusy}
                onClick={() => setReviewOpen(false)}
              >
                返回修改
              </button>
              <button
                type="button"
                className="btn-blue cw-press"
                style={{ flex: 1, justifyContent: 'center', height: 38 }}
                disabled={actionBusy}
                onClick={() => void handleConfirmPushDraft()}
              >
                {actionBusy ? '正在存入草稿箱…' : '我已核对，存入草稿箱'}
              </button>
            </div>
          </div>
        </div>
      )}
    </div>
  );
}
