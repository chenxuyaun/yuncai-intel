import { useEffect, useRef, useState, type ReactNode } from 'react';
import {
  Check,
  Copy,
  Download,
  ImageIcon,
  LayoutGrid,
  Loader2,
  Plus,
  RefreshCw,
  Send,
  Settings,
  Sparkles,
} from 'lucide-react';
import { withQueryToken } from '../utils/apiAuth';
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
  intel_update_article: '保存改稿',
  intel_derive_platform: '改写其他平台文案',
  intel_generate_cover: '生成封面图',
  intel_generate_illustration: '生成正文配图',
  intel_retry_run: '重新尝试',
  intel_reject_draft: '退回重写',
  intel_get_policy: '查看偏好设置',
  intel_update_policy: '更新偏好设置',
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
  draft_pushed: '已放进微信草稿箱',
  completed: '已完成',
  rejected: '已退回',
  interrupted: '已中断，可重试',
  failed: '没完成，可重试',
};

const STARTERS = [
  '帮我写一篇关于 2026 AI 办公工具的公众号文章，并配好封面',
  '帮我做一套 3 张关于极简书房的小红书图文',
  '生成 2 张清爽科技风格的封面插画',
];

function isBusyStatus(status?: string): boolean {
  return ['planned', 'collecting', 'decomposing', 'freezing', 'drafting', 'expanding_prompt', 'planning_cards', 'generating_images'].includes(
    status ?? ''
  );
}

/** Lightweight, safe Markdown renderer for comfortable article reading. */
function ArticlePreview({ markdown }: { markdown: string }) {
  const lines = markdown.split('\n');
  const blocks: ReactNode[] = [];
  let i = 0;

  while (i < lines.length) {
    const raw = lines[i];
    const line = raw.trim();
    if (!line) {
      i++;
      continue;
    }
    const imgMatch = line.match(/^!\[([^\]]*)\]\(([^)]+)\)$/);
    if (imgMatch) {
      const src = imgMatch[2].startsWith('/') ? withQueryToken(imgMatch[2]) : imgMatch[2];
      blocks.push(
        <figure key={i} className="cw-figure">
          <img src={src} alt={imgMatch[1] || '配图'} />
          {imgMatch[1] && imgMatch[1] !== '正文配图' && <figcaption>{imgMatch[1]}</figcaption>}
        </figure>
      );
      i++;
      continue;
    }
    if (line.startsWith('### ')) {
      blocks.push(<h3 key={i}>{line.slice(4)}</h3>);
      i++;
      continue;
    }
    if (line.startsWith('## ')) {
      blocks.push(<h2 key={i}>{line.slice(3)}</h2>);
      i++;
      continue;
    }
    if (line.startsWith('# ')) {
      blocks.push(<h1 key={i}>{line.slice(2)}</h1>);
      i++;
      continue;
    }
    if (line.startsWith('> ')) {
      blocks.push(<blockquote key={i}>{line.slice(2)}</blockquote>);
      i++;
      continue;
    }
    if (line.startsWith('|') && i + 1 < lines.length && lines[i + 1].trim().startsWith('|')) {
      const tableLines: string[] = [];
      while (i < lines.length && lines[i].trim().startsWith('|')) {
        tableLines.push(lines[i].trim());
        i++;
      }
      const rows = tableLines
        .filter((r) => !/^\|[\s:|-]+\|$/.test(r))
        .map((r) =>
          r
            .slice(1, r.endsWith('|') ? -1 : undefined)
            .split('|')
            .map((c) => c.trim())
        );
      if (rows.length > 0) {
        blocks.push(
          <div key={`t-${i}`} className="cw-table-wrap">
            <table>
              <thead>
                <tr>{rows[0].map((c, ci) => <th key={ci}>{c}</th>)}</tr>
              </thead>
              <tbody>
                {rows.slice(1).map((r, ri) => (
                  <tr key={ri}>{r.map((c, ci) => <td key={ci}>{c}</td>)}</tr>
                ))}
              </tbody>
            </table>
          </div>
        );
      }
      continue;
    }
    if (/^[-*]\s+/.test(line)) {
      const items: string[] = [];
      while (i < lines.length && /^[-*]\s+/.test(lines[i].trim())) {
        items.push(lines[i].trim().replace(/^[-*]\s+/, ''));
        i++;
      }
      blocks.push(
        <ul key={`ul-${i}`}>
          {items.map((it, idx) => <li key={idx}>{it}</li>)}
        </ul>
      );
      continue;
    }
    blocks.push(<p key={i}>{line}</p>);
    i++;
  }

  return <article className="cw-article">{blocks}</article>;
}

interface Props {
  runs: RunSummary[];
  activeRunId: string | null;
  trace: RunTraceData | null;
  chatMsgs: SimpleChatMsg[];
  chatBusy: boolean;
  actionBusy: boolean;
  onSelectRun: (id: string) => void;
  onNewChat: () => void;
  onSend: (text: string) => void;
  onApproveDraft: () => void;
  onRetry: (runId: string) => void;
  onOpenSettings: () => void;
  onOpenSystemView: () => void;
  onNotice: (msg: string) => void;
}

export function ChatWorkbench({
  runs,
  activeRunId,
  trace,
  chatMsgs,
  chatBusy,
  actionBusy,
  onSelectRun,
  onNewChat,
  onSend,
  onApproveDraft,
  onRetry,
  onOpenSettings,
  onOpenSystemView,
  onNotice,
}: Props) {
  const [input, setInput] = useState('');
  const [coverOk, setCoverOk] = useState(false);
  const endRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    endRef.current?.scrollIntoView({ behavior: 'smooth' });
  }, [chatMsgs, chatBusy]);

  // Check whether the active article run has a cover image without flashing broken icons.
  useEffect(() => {
    setCoverOk(false);
    if (!trace || trace.run.workflow_kind === 'image_batch' || trace.run.workflow_kind === 'xhs_card') return;
    if (!trace.run.article) return;
    let alive = true;
    const url = withQueryToken(`/api/v1/runs/${encodeURIComponent(trace.run.id)}/cover`);
    fetch(url, { method: 'GET' })
      .then((r) => {
        if (alive && r.ok) setCoverOk(true);
      })
      .catch(() => {});
    return () => {
      alive = false;
    };
  }, [trace?.run.id, trace?.run.article?.article_sha256, trace?.audits?.length]);

  const submit = (preset?: string) => {
    const text = (preset ?? input).trim();
    if (!text || chatBusy) return;
    setInput('');
    onSend(text);
  };

  const run = trace?.run;
  const kind = run?.workflow_kind ?? 'intel_article';
  const busyNow = isBusyStatus(run?.status);
  const failed = run?.status === 'failed' || run?.status === 'interrupted';
  const artJson = run?.artifact_json as
    | {
        title?: string;
        body?: string;
        tags?: string[];
        images?: { image_id: string; index: number; caption?: string; prompt: string; content_type: string; bytes: number; preview_url: string }[];
      }
    | null
    | undefined;
  const studioImages = Array.isArray(artJson?.images) ? artJson!.images! : [];

  const downloadText = (filename: string, text: string) => {
    const blob = new Blob([text], { type: 'text/markdown;charset=utf-8' });
    const a = document.createElement('a');
    a.href = URL.createObjectURL(blob);
    a.download = filename;
    a.click();
    URL.revokeObjectURL(a.href);
  };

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
              {runs.map((r) => (
                <option key={r.id} value={r.id}>
                  {r.objective.slice(0, 26)} · {STATUS_ZH[r.status] ?? r.status}
                </option>
              ))}
            </select>
          )}
        </div>

        <div className="cw-top-actions">
          <button type="button" className="tool-btn" onClick={onNewChat}>
            <Plus size={14} /> 新对话
          </button>
          <button type="button" className="icon-btn" title="偏好与模型设置" onClick={onOpenSettings}>
            <Settings size={16} />
          </button>
          <button type="button" className="tool-btn" onClick={onOpenSystemView} title="查看内部运行图与调试信息">
            <LayoutGrid size={14} /> 系统视图
          </button>
        </div>
      </header>

      <main className="cw-body">
        {/* Left: Calm Conversation Panel */}
        <section className="cw-chat-col" aria-label="对话操作区">
          <div className="cw-messages">
            {chatMsgs.length === 0 ? (
              <div className="cw-welcome">
                <h1>今天想做什么？</h1>
                <p>直接用大白话告诉我，查资料、写文章、配图、改稿我来办；满意了你再确认放进草稿箱。</p>
                <div className="cw-starters">
                  {STARTERS.map((s) => (
                    <button key={s} type="button" className="cw-starter-btn" onClick={() => submit(s)}>
                      {s}
                    </button>
                  ))}
                </div>
              </div>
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
                    {m.content || (chatBusy && m.role === 'assistant' ? (
                      <span className="cw-thinking"><Loader2 size={14} className="cw-spin" /> 正在处理…</span>
                    ) : '')}
                  </div>
                  {m.showSendDraft && (
                    <button
                      type="button"
                      className="btn-blue"
                      style={{ marginTop: 10, height: 32 }}
                      disabled={actionBusy}
                      onClick={onApproveDraft}
                    >
                      放进微信草稿箱
                    </button>
                  )}
                </div>
              ))
            )}
            <div ref={endRef} />
          </div>

          <div className="cw-composer-wrap">
            <div className="cw-composer">
              <textarea
                rows={2}
                value={input}
                onChange={(e) => setInput(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === 'Enter' && !e.shiftKey) {
                    e.preventDefault();
                    submit();
                  }
                }}
                placeholder="说一句话就行：写篇文章、配张封面、把标题改轻松点、做套小红书…"
              />
              <button
                type="button"
                className="btn-blue cw-send-btn"
                disabled={chatBusy || !input.trim()}
                onClick={() => submit()}
              >
                <Send size={14} /> 发送
              </button>
            </div>
          </div>
        </section>

        {/* Right: Clean Artifact Preview */}
        <section className="cw-preview-col" aria-label="成品预览">
          {!run ? (
            <div className="cw-empty-preview">
              <ImageIcon size={28} strokeWidth={1.5} />
              <p>在左边说说你想做什么，成品会自动呈现在这里</p>
            </div>
          ) : (
            <div className="cw-preview-card">
              <div className="cw-preview-head">
                <div>
                  <span className={`cw-status ${failed ? 'err' : busyNow ? 'busy' : 'ok'}`}>
                    {busyNow && <Loader2 size={12} className="cw-spin" />}
                    {STATUS_ZH[run.status] ?? run.status}
                  </span>
                </div>
                <div className="cw-preview-actions">
                  {kind === 'intel_article' && run.article && (
                    <>
                      <button
                        type="button"
                        className="tool-btn"
                        onClick={() => {
                          void navigator.clipboard.writeText(run.article!.markdown);
                          onNotice('已复制全文');
                        }}
                      >
                        <Copy size={13} /> 复制正文
                      </button>
                      <button
                        type="button"
                        className="tool-btn"
                        onClick={() => downloadText(`${run.article!.title || 'article'}.md`, run.article!.markdown)}
                      >
                        <Download size={13} /> 下载
                      </button>
                      <button
                        type="button"
                        className="btn-blue"
                        disabled={actionBusy || busyNow}
                        onClick={onApproveDraft}
                      >
                        {run.status === 'draft_pushed' ? '再推一次草稿箱' : '放进微信草稿箱'}
                      </button>
                    </>
                  )}
                  {kind === 'xhs_card' && artJson?.title && (
                    <button
                      type="button"
                      className="btn-blue"
                      onClick={() => {
                        const tags = (artJson.tags ?? []).map((t) => (t.startsWith('#') ? t : `#${t}`)).join(' ');
                        void navigator.clipboard.writeText(`${artJson.title}\n\n${artJson.body ?? ''}\n\n${tags}`.trim());
                        onNotice('已复制整套小红书文案');
                      }}
                    >
                      <Copy size={13} /> 复制整套文案
                    </button>
                  )}
                  {failed && (
                    <button type="button" className="btn-blue" disabled={actionBusy} onClick={() => onRetry(run.id)}>
                      <RefreshCw size={13} /> 再试一次
                    </button>
                  )}
                </div>
              </div>

              <div className="cw-preview-scroll">
                {failed && (
                  <div className="cw-error-box">
                    <strong>这次没能完成</strong>
                    <p>{run.error || '遇到一点意外，可以点右上角「再试一次」。'}</p>
                  </div>
                )}

                {kind === 'intel_article' && (
                  run.article ? (
                    <div className="cw-doc-sheet">
                      {coverOk && (
                        <img
                          className="cw-cover-img"
                          src={withQueryToken(`/api/v1/runs/${encodeURIComponent(run.id)}/cover`)}
                          alt="文章封面"
                        />
                      )}
                      <ArticlePreview markdown={run.article.markdown} />
                    </div>
                  ) : busyNow ? (
                    <div className="cw-progress-box">
                      <Loader2 size={20} className="cw-spin" />
                      <strong>{STATUS_ZH[run.status] ?? '正在制作…'}</strong>
                      <p>主题：{run.objective}</p>
                    </div>
                  ) : !failed ? (
                    <div className="cw-empty-preview"><p>暂无正文内容</p></div>
                  ) : null
                )}

                {(kind === 'image_batch' || kind === 'xhs_card') && (
                  <div className="cw-studio-sheet">
                    {kind === 'xhs_card' && artJson?.title && (
                      <div className="cw-xhs-copy">
                        <h2>{artJson.title}</h2>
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
                    {studioImages.length === 0 && busyNow ? (
                      <div className="cw-progress-box">
                        <Loader2 size={20} className="cw-spin" />
                        <strong>{STATUS_ZH[run.status] ?? '正在生成图片…'}</strong>
                        <p>{run.objective}</p>
                      </div>
                    ) : (
                      <div className={`cw-img-grid ${kind === 'xhs_card' ? 'portrait' : ''}`}>
                        {studioImages.map((img) => {
                          const src = withQueryToken(img.preview_url);
                          return (
                            <div key={img.image_id} className="cw-img-card">
                              <a href={src} target="_blank" rel="noreferrer">
                                <img src={src} alt={img.caption || img.prompt} />
                              </a>
                              <div className="cw-img-foot">
                                <span>{img.caption || `第 ${img.index} 张`}</span>
                                <a
                                  href={src}
                                  download={`${kind === 'xhs_card' ? 'xhs' : 'img'}-${img.index}.${img.content_type.split('/')[1] || 'png'}`}
                                >
                                  <Download size={13} /> 下载
                                </a>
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
    </div>
  );
}
