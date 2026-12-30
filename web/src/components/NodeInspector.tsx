import { useMemo, useState } from 'react';
import {
  AlertTriangle,
  ArrowRight,
  CheckCircle2,
  Copy,
  ExternalLink,
  GitFork,
  Lock,
  LockOpen,
  Shield,
  ShieldCheck,
  X,
} from 'lucide-react';
import { ARCH_EDGES, ARCH_NODES, type ArchNodeDef, type RuntimeStatus } from '../data/archData';
import { pickLatestAuditByAction } from '../utils/traceHelpers';
import type { EventFrameLite, RunTraceData } from '../types';

type TabId = 'summary' | 'runtime' | 'redacted' | 'contract';

const STATUS_LABEL: Record<RuntimeStatus, string> = {
  done: '已完成',
  active: '运行中',
  wait: '待审批',
  error: '异常/驳回',
  skipped: '已跳过',
  idle: '未触发',
  dormant: '未启用',
  planned: '规划中',
};

function shortHash(h?: string | null, n = 14): string {
  if (!h) return '—';
  return h.length > n ? `${h.slice(0, n)}…` : h;
}

function fmtTime(iso?: string | null): string {
  if (!iso) return '—';
  const d = new Date(iso);
  return Number.isNaN(d.getTime()) ? iso : d.toLocaleTimeString('zh-CN', { hour12: false });
}

interface Props {
  node: ArchNodeDef;
  status: RuntimeStatus;
  trace: RunTraceData | null;
  events: EventFrameLite[];
  wsLive: boolean;
  busy: boolean;
  onClose: () => void;
  onSelectNode: (id: string) => void;
  onJumpCrates: (crateName: string) => void;
  onApprove: (approved: boolean) => void;
  onFork: (note: string) => void;
  onRetry?: (runId: string) => void;
  onSaveArticle: (markdown: string) => Promise<void>;
  onRevise?: (extraNote?: string) => Promise<{
    previous_sha256: string;
    new_sha256: string;
    previous_markdown: string;
    revised_markdown: string;
    draft_model?: string;
    verify?: { verdict?: string; issue_count?: number; summary?: string } | null;
  } | null>;
  onRefresh?: () => Promise<void>;
  onOpenDiff: () => void;
  onNotice: (msg: string) => void;
  approvalInvalidated?: { signedHash: string; currentHash: string } | null;
}

export function NodeInspector({
  node,
  status,
  trace,
  events,
  wsLive,
  busy,
  onClose,
  onSelectNode,
  onJumpCrates,
  onApprove,
  onFork,
  onRetry,
  onSaveArticle,
  onRevise,
  onRefresh,
  onOpenDiff,
  onNotice,
  approvalInvalidated,
}: Props) {
  const [tab, setTab] = useState<TabId>('summary');
  const [claimFilter, setClaimFilter] = useState('');
  const [forkNote, setForkNote] = useState('');
  const [editingArticle, setEditingArticle] = useState(false);
  const [draftEdit, setDraftEdit] = useState('');
  const [previewSnapId, setPreviewSnapId] = useState<string | null>(null);
  const [previewData, setPreviewData] = useState<{ text: string; byte_len: number; truncated: boolean; masked: number } | null>(null);
  const [previewLoading, setPreviewLoading] = useState(false);
  const [deriveBusy, setDeriveBusy] = useState<string | null>(null);
  const [derived, setDerived] = useState<{
    platform: string;
    compliance_mode: string;
    title?: string;
    body?: string;
    tags?: string[];
    tweets?: string[];
    cover_prompt?: string;
    valid_refs?: string[];
    dropped_refs?: string[];
    cost_usd?: number;
  } | null>(null);
  const [coverBusy, setCoverBusy] = useState(false);
  const [coverUrl, setCoverUrl] = useState<string | null>(null);
  const [coverMsg, setCoverMsg] = useState<string | null>(null);
  const [illuBusy, setIlluBusy] = useState(false);
  const [illuUrl, setIlluUrl] = useState<string | null>(null);
  const [illuMsg, setIlluMsg] = useState<string | null>(null);
  const [illuPrompt, setIlluPrompt] = useState('');
  const [illuSection, setIlluSection] = useState<string>('end');
  const articleSections = useMemo(() => {
    const md = trace?.run.article?.markdown ?? '';
    return md
      .split('\n')
      .filter((l) => l.startsWith('## '))
      .map((l) => l.slice(3).trim());
  }, [trace?.run.article?.markdown]);
  const [reviseNote, setReviseNote] = useState('');
  const [reviseBusy, setReviseBusy] = useState(false);
  const [reviseResult, setReviseResult] = useState<{
    previous_sha256: string;
    new_sha256: string;
    previous_markdown: string;
    revised_markdown: string;
    draft_model?: string;
    verify?: { verdict?: string; issue_count?: number; summary?: string } | null;
  } | null>(null);
  const [showReviseDiff, setShowReviseDiff] = useState(false);

  const runDerive = async (platform: 'xiaohongshu' | 'x_thread') => {
    if (!trace?.run.id) return;
    setDeriveBusy(platform);
    setDerived(null);
    try {
      const res = await fetch(`/api/v1/runs/${encodeURIComponent(trace.run.id)}/derive`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ platform }),
      });
      const d = await res.json();
      if (!res.ok) throw new Error(d.error || `HTTP ${res.status}`);
      setDerived(d);
      onNotice(platform === 'xiaohongshu' ? '已生成小红书图文派生文案' : '已生成 X 线程（仅人工复制）');
    } catch (e) {
      onNotice(`派生失败：${e instanceof Error ? e.message : ''}`);
    } finally {
      setDeriveBusy(null);
    }
  };

  const runCover = async () => {
    if (!trace?.run.id) return;
    setCoverBusy(true);
    setCoverMsg(null);
    try {
      const res = await fetch(`/api/v1/runs/${encodeURIComponent(trace.run.id)}/cover`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ prompt: derived?.cover_prompt || undefined, size: '1280x544' }),
      });
      const d = await res.json();
      if (!res.ok) throw new Error(d.error || `HTTP ${res.status}`);
      setCoverUrl(`${d.preview_url}?t=${Date.now()}`);
      setCoverMsg(`已存入 SeaweedFS（${d.bytes} B），审批推草稿时自动作为封面`);
      onNotice('封面已生成并保存至 SeaweedFS');
    } catch (e) {
      setCoverMsg(e instanceof Error ? e.message : '封面生成失败');
    } finally {
      setCoverBusy(false);
    }
  };

  const toggleSnapPreview = async (snapId: string) => {
    if (previewSnapId === snapId) {
      setPreviewSnapId(null);
      setPreviewData(null);
      return;
    }
    setPreviewSnapId(snapId);
    setPreviewLoading(true);
    setPreviewData(null);
    try {
      const res = await fetch(`/api/v1/snapshots/${encodeURIComponent(snapId)}/preview`);
      const d = await res.json();
      if (!res.ok) throw new Error(d.error || `HTTP ${res.status}`);
      setPreviewData({
        text: d.text ?? '',
        byte_len: d.byte_len ?? 0,
        truncated: Boolean(d.truncated),
        masked: d.redaction_summary?.masked_count ?? 0,
      });
    } catch (e) {
      setPreviewData({ text: `预览失败：${e instanceof Error ? e.message : ''}`, byte_len: 0, truncated: false, masked: 0 });
    } finally {
      setPreviewLoading(false);
    }
  };

  const upstream = useMemo(
    () => ARCH_EDGES.filter((e) => e.to === node.id).map((e) => ARCH_NODES.find((n) => n.id === e.from)).filter(Boolean) as ArchNodeDef[],
    [node.id]
  );
  const downstream = useMemo(
    () => ARCH_EDGES.filter((e) => e.from === node.id).map((e) => ARCH_NODES.find((n) => n.id === e.to)).filter(Boolean) as ArchNodeDef[],
    [node.id]
  );
  const nodeCheckpoints = useMemo(
    () => (trace?.checkpoints ?? []).filter((cp) => node.checkpointNames.includes(cp.node_name)),
    [trace, node.checkpointNames]
  );
  const nodeEvents = useMemo(
    () => events.filter((ev) => ev.node_id && node.sseIds.includes(ev.node_id)),
    [events, node.sseIds]
  );
  const filteredClaims = useMemo(() => {
    const q = claimFilter.trim().toLowerCase();
    const list = trace?.claims ?? [];
    if (!q) return list;
    return list.filter(
      (c) =>
        c.subject_entity.toLowerCase().includes(q) ||
        c.statement.toLowerCase().includes(q) ||
        c.verbatim_quote.toLowerCase().includes(q)
    );
  }, [trace?.claims, claimFilter]);

  const laneLabel = node.lane === 'L1' ? 'L1 控制面' : node.lane === 'L2' ? 'L2 异步事件面' : 'L3 可信输出面';

  return (
    <aside className="insp-drawer" aria-label={`${node.name} 节点检查器`}>
      <header className="insp-head">
        <div className="insp-head-main">
          <div className="insp-title-row">
            <h2>{node.name}</h2>
            <span className={`rf-status-pill status-${status}`}>
              <span className={`rf-status-dot status-${status}`} />
              {STATUS_LABEL[status]}
            </span>
          </div>
          <p className="insp-sub">
            {node.subtitle} · {laneLabel} · <code>{node.endpoint}</code>
          </p>
        </div>
        <div className="insp-head-actions">
          <button
            type="button"
            className="icon-btn"
            title="复制深链"
            onClick={() => {
              const url = `${window.location.origin}/?node=${node.id}#trace`;
              void navigator.clipboard.writeText(url);
              onNotice(`已复制节点深链：${node.name}`);
            }}
          >
            <Copy size={15} />
          </button>
          <button type="button" className="icon-btn" onClick={onClose} aria-label="关闭检查器">
            <X size={16} />
          </button>
        </div>
      </header>

      <nav className="insp-tabs" role="tablist">
        {(
          [
            ['summary', '摘要'],
            ['runtime', '执行'],
            ['redacted', '脱敏'],
            ['contract', '契约'],
          ] as [TabId, string][]
        ).map(([id, label]) => (
          <button
            key={id}
            type="button"
            role="tab"
            aria-selected={tab === id}
            className={`insp-tab ${tab === id ? 'active' : ''}`}
            onClick={() => setTab(id)}
          >
            {label}
          </button>
        ))}
      </nav>

      <div className="insp-body">
        {tab === 'summary' && (
          <>
            <section className="insp-section">
              <h3>为什么这样设计</h3>
              <p className="insp-p">{node.solution}</p>
              <div className="insp-kv-line">
                <span className="rf-solves-tag">解决</span>
                <span>{node.solves}</span>
              </div>
              <div className="insp-code-box">
                <div className="insp-code-label">核心抽象对象 / 契约</div>
                <code>{node.abstraction}</code>
              </div>
            </section>

            <section className="insp-why-card">
              <div className="insp-why-head">
                <AlertTriangle size={14} />
                <strong>Why NOT 备选方案 / 架构取舍</strong>
              </div>
              <p>{node.whyNot}</p>
            </section>

            <section className="insp-section">
              <h3>硬红线不变式</h3>
              <div className="insp-invariant-box">
                <ShieldCheck size={15} />
                <span>{node.invariant}</span>
              </div>
            </section>

            <section className="insp-section">
              <h3>使用技术栈</h3>
              <div className="insp-chip-wrap">
                {node.tech.map((t) => (
                  <code key={t} className="insp-tech-chip">{t}</code>
                ))}
              </div>
            </section>

            <section className="insp-section">
              <h3>链路位置</h3>
              <div className="insp-chain">
                {upstream.map((u) => (
                  <button key={u.id} type="button" className="insp-chain-node" onClick={() => onSelectNode(u.id)}>
                    {u.name}
                  </button>
                ))}
                {upstream.length > 0 && <ArrowRight size={13} className="insp-muted-icon" />}
                <span className="insp-chain-current">{node.name}</span>
                {downstream.length > 0 && <ArrowRight size={13} className="insp-muted-icon" />}
                {downstream.map((d) => (
                  <button key={d.id} type="button" className="insp-chain-node" onClick={() => onSelectNode(d.id)}>
                    {d.name}
                  </button>
                ))}
              </div>
            </section>
          </>
        )}

        {tab === 'runtime' && (
          <>
            {nodeCheckpoints.length > 0 && (
              <section className="insp-section">
                <h3>真实检查点（PG18）</h3>
                {nodeCheckpoints.map((cp) => (
                  <div key={cp.id} className="insp-stat-card">
                    <div className="insp-row-between">
                      <strong>{cp.node_name}</strong>
                      <span className="tabular insp-accent">{cp.latency_ms}ms · {fmtTime(cp.created_at)}</span>
                    </div>
                    <p className="insp-p-sm">{cp.summary}</p>
                    <div className="insp-mini-grid tabular">
                      <div><span>Input</span><strong>{cp.input_tokens}</strong></div>
                      <div><span>Cache</span><strong>{cp.cached_input_tokens}</strong></div>
                      <div><span>Output</span><strong>{cp.output_tokens}</strong></div>
                      <div><span>Cost</span><strong>${cp.cost_usd.toFixed(4)}</strong></div>
                    </div>
                    <code className="insp-mono-muted">idem: {shortHash(cp.idempotency_key, 20)}</code>
                  </div>
                ))}
              </section>
            )}

            {node.id === 'gateway' && (
              <section className="insp-section">
                <h3>网关实时健康</h3>
                <div className="insp-mini-grid two">
                  <div><span>PostgreSQL 18</span><strong>{trace?.gateway?.postgres_connected ? '已连接' : '—'}</strong></div>
                  <div><span>WebSocket</span><strong>{wsLive ? '实时推送' : '断开'}</strong></div>
                  <div><span>DeepSeek Key</span><strong>{trace?.gateway?.deepseek_configured ? '已配置' : '未配置'}</strong></div>
                  <div><span>群发接口</span><strong className="green-ink">{trace?.gateway?.freepublish_blocked ? '物理阻断' : '—'}</strong></div>
                </div>
                <div className="insp-link-row">
                  <a href="/openapi.json" target="_blank" rel="noreferrer">OpenAPI 3.1 <ExternalLink size={12} /></a>
                  <a href="/api/v1/architecture/manifest" target="_blank" rel="noreferrer">Manifest JSON <ExternalLink size={12} /></a>
                </div>
              </section>
            )}

            {node.id === 'orchestrator' && trace && (
              <section className="insp-section">
                {(trace.run.status === 'interrupted' || trace.run.status === 'failed') && onRetry && (
                  <div className="insp-dual-hash" style={{ marginBottom: 8 }}>
                    <div className="insp-why-head" style={{ color: '#B91C1C' }}>
                      <AlertTriangle size={14} />
                      <strong>{trace.run.status === 'interrupted' ? '任务因服务重启已中断' : '任务执行失败'}</strong>
                    </div>
                    {trace.run.error && <p className="insp-p-sm">{trace.run.error}</p>}
                    <button
                      type="button"
                      className="btn-blue"
                      disabled={busy}
                      onClick={() => onRetry(trace.run.id)}
                    >
                      {trace.run.evidence_bundle ? '从冻结证据包一键重试' : '按原选题一键重试'}
                    </button>
                  </div>
                )}
                <h3>四维硬预算（4D Budget）</h3>
                <p className="insp-p-sm">{trace.run.objective}</p>
                <div className="insp-budget-list tabular">
                  {[
                    ['Turns 轮次', trace.run.usage.turns_used, trace.run.budget.max_turns, ''],
                    ['Tool Calls 工具', trace.run.usage.tool_calls_used, trace.run.budget.max_tool_calls, ''],
                    ['Tokens 总量', trace.run.usage.input_tokens + trace.run.usage.output_tokens, trace.run.budget.max_total_tokens, ''],
                    ['Cost USD 费用', trace.run.usage.cost_usd, trace.run.budget.max_cost_usd, '$'],
                  ].map(([label, used, max, p]) => {
                    const pct = Math.min(100, (Number(used) / Math.max(0.0001, Number(max))) * 100);
                    return (
                      <div key={String(label)} className="insp-budget-row">
                        <div>
                          <span>{label}</span>
                          <strong>{p}{typeof used === 'number' && p ? used.toFixed(4) : used} / {p}{max}</strong>
                        </div>
                        <div className="insp-bar-track">
                          <div className={`insp-bar-fill ${pct >= 95 ? 'danger' : pct >= 80 ? 'warn' : ''}`} style={{ width: `${Math.max(2, pct)}%` }} />
                        </div>
                      </div>
                    );
                  })}
                </div>
              </section>
            )}

            {node.id === 'ingestor' && (
              <section className="insp-section">
                <h3>真实抓取快照 ({trace?.snapshots.length ?? 0})</h3>
                {(trace?.snapshots ?? []).length === 0 ? (
                  <p className="insp-empty">当前运行未产生抓取快照（分叉运行跳过采集时为正常现象）。</p>
                ) : (
                  <div className="insp-list">
                    {trace!.snapshots.map((s) => (
                      <div key={s.id} className="insp-item">
                        <div className="insp-row-between">
                          <span className="insp-pill-gray">T{s.authority_tier}</span>
                          <span className="insp-muted">{s.source_provider} · {fmtTime(s.fetched_at)}</span>
                        </div>
                        <a className="insp-ext-link" href={s.canonical_url} target="_blank" rel="noreferrer">{s.canonical_url}</a>
                        <code className="insp-mono-muted">sha256: {shortHash(s.content_sha256, 20)}</code>
                      </div>
                    ))}
                  </div>
                )}
              </section>
            )}

            {node.id === 'seaweedfs' && (
              <section className="insp-section">
                <h3>Bronze Zstd 对象 ({trace?.snapshots.length ?? 0})</h3>
                {(trace?.snapshots ?? []).length === 0 ? (
                  <p className="insp-empty">—</p>
                ) : (
                  <div className="insp-list">
                    {trace!.snapshots.map((s) => (
                      <div key={s.id} className="insp-item">
                        <code className="insp-mono-wrap">{s.s3_bronze_uri}</code>
                        <div className="insp-row-between">
                          <span className="insp-muted">内容寻址 · Zstd · {fmtTime(s.fetched_at)}</span>
                          <button
                            type="button"
                            className={`tool-btn ${previewSnapId === s.id ? 'active' : ''}`}
                            style={{ height: 26, padding: '0 9px', fontSize: 11.5 }}
                            onClick={() => void toggleSnapPreview(s.id)}
                          >
                            {previewSnapId === s.id ? '收起预览' : '预览原文'}
                          </button>
                        </div>
                        {previewSnapId === s.id && (
                          <div className="insp-article" style={{ maxHeight: 240, flexShrink: 0 }}>
                            {previewLoading
                              ? '受限解压并脱敏中（上限 256 KB）…'
                              : previewData
                                ? `[${previewData.byte_len} B${previewData.truncated ? ' · 已截断' : ''} · 脱敏 ${previewData.masked} 项]\n\n${previewData.text}`
                                : ''}
                          </div>
                        )}
                      </div>
                    ))}
                  </div>
                )}
              </section>
            )}

            {node.id === 'outbox' && (
              <section className="insp-section">
                <h3>发件箱状态 ({trace?.counts.outbox_published ?? 0}/{trace?.counts.outbox_total ?? 0})</h3>
                <div className="insp-list">
                  {(trace?.outbox_events ?? []).map((o) => (
                    <div key={o.id} className="insp-item">
                      <div className="insp-row-between">
                        <code className="insp-tech-chip">{o.subject}</code>
                        <span className={`rf-status-pill status-${o.published_at ? 'done' : 'wait'}`}>
                          {o.published_at ? '已投递' : '待中继'}
                        </span>
                      </div>
                      <span className="insp-muted tabular">重试 {o.attempts} · {fmtTime(o.published_at || o.created_at)}</span>
                    </div>
                  ))}
                  {(trace?.outbox_events ?? []).length === 0 && <p className="insp-empty">—</p>}
                </div>
              </section>
            )}

            {node.id === 'nats' && (
              <section className="insp-section">
                <h3>JetStream 实时监控 (/jsz)</h3>
                {!trace?.nats?.available ? (
                  <p className="insp-empty">监控端口未连接（{trace?.nats?.error ?? '未接入'}）。</p>
                ) : (
                  <div className="insp-list">
                    {(trace.nats.streams ?? []).map((s) => (
                      <div key={s.name} className="insp-item">
                        <div className="insp-row-between">
                          <strong>{s.name}</strong>
                          <span className="insp-pill-gray tabular">{s.messages} msg · {s.bytes} B</span>
                        </div>
                        {s.consumers.length === 0 ? (
                          <span className="insp-muted">无持久消费者</span>
                        ) : (
                          s.consumers.map((c) => (
                            <div key={c.name} className="insp-consumer-row tabular">
                              <code>{c.name}</code>
                              <span>ACK {c.ack_floor}/{c.delivered}</span>
                              <span>pending {c.num_pending}</span>
                              <span>redeliv {c.num_redelivered}</span>
                            </div>
                          ))
                        )}
                      </div>
                    ))}
                  </div>
                )}
              </section>
            )}

            {node.id === 'decomposer' && trace && (
              <section className="insp-section">
                <h3>清洗分块与幂等统计</h3>
                <div className="insp-mini-grid two tabular">
                  <div><span>文档数</span><strong>{trace.counts.documents}</strong></div>
                  <div><span>分块数</span><strong>{trace.counts.chunks}</strong></div>
                  <div><span>实体 / 关系</span><strong>{trace.counts.entities} / {trace.counts.relations}</strong></div>
                  <div><span>幂等消费记录</span><strong>{trace.processed_events_count}</strong></div>
                </div>
                <div className="insp-list">
                  {trace.documents.map((d) => (
                    <div key={d.id} className="insp-item">
                      <div className="insp-row-between">
                        <strong className="insp-trunc">{d.title}</strong>
                        <span className="insp-pill-gray">T{d.authority_tier}</span>
                      </div>
                      <span className="insp-muted tabular">{d.char_len} 字 · {d.chunk_count} 块 · 噪声 {(d.noise_ratio * 100).toFixed(1)}%</span>
                    </div>
                  ))}
                </div>
              </section>
            )}

            {node.id === 'kb' && (
              <section className="insp-section">
                <h3>逐字核验断言 ({trace?.counts.verified_claims ?? 0}/{trace?.counts.claims ?? 0})</h3>
                <input
                  className="insp-input"
                  value={claimFilter}
                  onChange={(e) => setClaimFilter(e.target.value)}
                  placeholder="搜索实体、断言或原文引句…"
                />
                <div className="insp-list">
                  {filteredClaims.slice(0, 20).map((c) => (
                    <div key={c.id} className="insp-item">
                      <div className="insp-row-between">
                        <strong>{c.subject_entity}</strong>
                        <span className={`rf-status-pill status-${c.quote_verified ? 'done' : 'error'}`}>
                          {c.quote_verified ? '逐字命中' : '未验证'}
                        </span>
                      </div>
                      <p className="insp-p-sm">{c.statement}</p>
                      <blockquote className="insp-quote">“{c.verbatim_quote}”</blockquote>
                      <span className="insp-muted">T{c.authority_tier} · {c.source_title}</span>
                    </div>
                  ))}
                </div>
              </section>
            )}

            {node.id === 'evidence' && (
              <section className="insp-section">
                <h3>不可变证据包 (Frozen Bundle)</h3>
                {!trace?.run.evidence_bundle ? (
                  <p className="insp-empty">尚未冻结证据包。</p>
                ) : (
                  <>
                    <div className="insp-lock-banner">
                      <Lock size={14} />
                      <code>bundle_sha256: {shortHash(trace.run.evidence_bundle.bundle_sha256, 20)}</code>
                    </div>
                    <div className="insp-fork-bar">
                      <input
                        className="insp-input"
                        value={forkNote}
                        onChange={(e) => setForkNote(e.target.value)}
                        placeholder="输入新角度，零采集成本分叉重写…"
                      />
                      <button
                        type="button"
                        className="btn-blue"
                        disabled={busy}
                        onClick={() => {
                          onFork(forkNote.trim() || '换个更锋利的工程视角重写');
                          setForkNote('');
                        }}
                      >
                        <GitFork size={13} /> 分叉
                      </button>
                    </div>
                    <button type="button" className="btn-ghost-full" onClick={onOpenDiff}>
                      打开双版本分叉对比（Fork Diff）
                    </button>
                    <div className="insp-list">
                      {trace.run.evidence_bundle.items.map((e) => (
                        <div key={e.ref_code} className="insp-item">
                          <div className="insp-row-between">
                            <span className="insp-ref-pill">{e.ref_code}</span>
                            <span className="insp-muted insp-trunc">{e.source_title}</span>
                          </div>
                          <blockquote className="insp-quote">“{e.verbatim_quote}”</blockquote>
                        </div>
                      ))}
                    </div>
                  </>
                )}
              </section>
            )}

            {node.id === 'writer' && (
              <section className="insp-section">
                <h3>成稿引用审计</h3>
                {trace?.run.article ? (
                  <>
                    <div className="insp-mini-grid two tabular">
                      <div><span>引用覆盖率</span><strong className="green-ink">{Math.round(trace.run.article.citation_coverage * 100)}%</strong></div>
                      <div><span>合法 / 虚构</span><strong>{trace.run.article.valid_citations.length} / {trace.run.article.invalid_citations.length}</strong></div>
                    </div>
                    <code className="insp-mono-wrap">article_sha256: {trace.run.article.article_sha256}</code>
                    <div className="insp-row-between">
                      <strong className="insp-trunc">{trace.run.article.title}</strong>
                      <div style={{ display: 'flex', gap: 10, flexShrink: 0, whiteSpace: 'nowrap' }}>
                        <button
                          type="button"
                          className="link-btn"
                          style={{ whiteSpace: 'nowrap' }}
                          onClick={() => {
                            if (!editingArticle) setDraftEdit(trace.run.article!.markdown);
                            setEditingArticle((v) => !v);
                          }}
                        >
                          {editingArticle ? '取消编辑' : '改稿重算哈希'}
                        </button>
                        <button
                          type="button"
                          className="link-btn"
                          style={{ whiteSpace: 'nowrap' }}
                          onClick={() => {
                            void navigator.clipboard.writeText(trace.run.article!.markdown);
                            onNotice('已复制成稿 Markdown');
                          }}
                        >
                          复制正文
                        </button>
                      </div>
                    </div>
                    {editingArticle ? (
                      <div style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
                        <textarea
                          className="insp-article"
                          style={{ width: '100%', minHeight: 200, resize: 'vertical', fontFamily: 'inherit' }}
                          value={draftEdit}
                          onChange={(e) => setDraftEdit(e.target.value)}
                        />
                        <button
                          type="button"
                          className="btn-blue"
                          disabled={busy || !draftEdit.trim()}
                          onClick={() => {
                            void onSaveArticle(draftEdit).then(() => setEditingArticle(false));
                          }}
                        >
                          保存并重算 SHA-256（旧审批自动失效）
                        </button>
                      </div>
                    ) : (
                      <div className="insp-article">{trace.run.article.markdown}</div>
                    )}

                    <div style={{ marginTop: 6, paddingTop: 10, borderTop: '1px dashed #E2E8F0', display: 'flex', flexDirection: 'column', gap: 8 }}>
                      <div className="insp-row-between">
                        <strong style={{ fontSize: 12 }}>多平台一键派生 &amp; 封面</strong>
                        <span className={`rf-status-pill status-${trace.gateway?.muse2api_configured ? 'done' : 'dormant'}`}>
                          Muse2API {trace.gateway?.muse2api_configured ? '已配置' : '未配置'}
                        </span>
                      </div>
                      <div style={{ display: 'flex', gap: 6, flexWrap: 'wrap' }}>
                        <button type="button" className="tool-btn" disabled={deriveBusy !== null} onClick={() => void runDerive('xiaohongshu')}>
                          {deriveBusy === 'xiaohongshu' ? '生成中…' : '小红书图文'}
                        </button>
                        <button type="button" className="tool-btn" disabled={deriveBusy !== null} onClick={() => void runDerive('x_thread')}>
                          {deriveBusy === 'x_thread' ? '生成中…' : 'X 线程（仅复制）'}
                        </button>
                        <button type="button" className="tool-btn" disabled={coverBusy} onClick={() => void runCover()}>
                          {coverBusy ? '生图中…' : '生成封面图'}
                        </button>
                        <button
                          type="button"
                          className="tool-btn"
                          disabled={illuBusy}
                          onClick={async () => {
                            if (!trace?.run.id) return;
                            setIlluBusy(true);
                            setIlluMsg(null);
                            const secIdx = illuSection === 'end' ? undefined : Number(illuSection);
                            const secLabel = secIdx !== undefined ? articleSections[secIdx] : undefined;
                            try {
                              const res = await fetch(`/api/v1/runs/${encodeURIComponent(trace.run.id)}/illustrations`, {
                                method: 'POST',
                                headers: { 'Content-Type': 'application/json' },
                                body: JSON.stringify({
                                  append_to_article: true,
                                  size: '1024x576',
                                  prompt: illuPrompt.trim() || (secLabel ? `极简扁平概念配图，无任何文字与水印，主题「${secLabel}」，白底蓝青线条，技术专栏质感` : undefined),
                                  alt: secLabel || '正文配图',
                                  insert_after_section: secIdx,
                                }),
                              });
                              const d = await res.json();
                              if (!res.ok) throw new Error(d.error || `HTTP ${res.status}`);
                              setIlluUrl(`${d.preview_url}?t=${Date.now()}`);
                              setIlluMsg(`已插入${secLabel ? `「${secLabel}」之后` : '正文末尾'}（${d.bytes} B · ${d.content_type}），推微信草稿自动转存 CDN`);
                              setIlluPrompt('');
                              if (onRefresh) await onRefresh();
                            } catch (e) {
                              setIlluMsg(e instanceof Error ? e.message : '插图生成失败');
                            } finally {
                              setIlluBusy(false);
                            }
                          }}
                        >
                          {illuBusy ? '生成中…' : '生成正文插图'}
                        </button>
                      </div>
                      <div style={{ display: 'grid', gridTemplateColumns: '140px 1fr', gap: 6 }}>
                        <select
                          className="insp-input"
                          style={{ height: 30, fontSize: 11.5 }}
                          aria-label="插图插入位置"
                          value={illuSection}
                          onChange={(e) => setIlluSection(e.target.value)}
                        >
                          <option value="end">插到文末</option>
                          {articleSections.map((title, idx) => (
                            <option key={`${idx}-${title}`} value={String(idx)}>
                              第 {idx + 1} 节后：{title.slice(0, 14)}
                            </option>
                          ))}
                        </select>
                        <input
                          className="insp-input"
                          style={{ height: 30, fontSize: 11.5 }}
                          placeholder="可选：自定义插图画面（留空按所选小节生成）"
                          value={illuPrompt}
                          onChange={(e) => setIlluPrompt(e.target.value)}
                        />
                      </div>
                      {coverMsg && <span className="insp-muted">{coverMsg}</span>}
                      {coverUrl && (
                        <img
                          src={coverUrl}
                          alt="Muse2API 生成封面"
                          style={{ width: '100%', borderRadius: 10, border: '1px solid #E2E8F0' }}
                        />
                      )}
                      {illuMsg && <span className="insp-muted">{illuMsg}</span>}
                      {illuUrl && (
                        <img
                          src={illuUrl}
                          alt="正文配图预览"
                          style={{ width: '100%', borderRadius: 10, border: '1px solid #E2E8F0' }}
                        />
                      )}
                      {derived && (
                        <div className="insp-item" style={{ gap: 6 }}>
                          <div className="insp-row-between">
                            <strong>{derived.platform === 'xiaohongshu' ? '小红书图文文案' : 'X 线程'}</strong>
                            <span className="insp-pill-gray">{derived.compliance_mode}</span>
                          </div>
                          {derived.platform === 'xiaohongshu' ? (
                            <>
                              <div style={{ fontSize: 12.5, fontWeight: 700 }}>{derived.title}</div>
                              <div className="insp-article" style={{ maxHeight: 170, flexShrink: 0 }}>{derived.body}</div>
                              <div className="insp-chip-wrap">
                                {(derived.tags ?? []).map((t) => <span key={t} className="insp-ref-pill">#{t}</span>)}
                              </div>
                            </>
                          ) : (
                            <div className="insp-list">
                              {(derived.tweets ?? []).map((tw, i) => (
                                <div key={i} className="insp-article" style={{ maxHeight: 110, flexShrink: 0, padding: 8 }}>{tw}</div>
                              ))}
                            </div>
                          )}
                          <div className="insp-row-between">
                            <span className="insp-muted tabular">
                              合法引用 {(derived.valid_refs ?? []).join(', ') || '—'} · 剔除 {(derived.dropped_refs ?? []).length}
                            </span>
                            <button
                              type="button"
                              className="link-btn"
                              onClick={() => {
                                const text =
                                  derived.platform === 'xiaohongshu'
                                    ? `${derived.title ?? ''}\n\n${derived.body ?? ''}\n\n${(derived.tags ?? []).map((t) => `#${t}`).join(' ')}`
                                    : (derived.tweets ?? []).join('\n\n---\n\n');
                                void navigator.clipboard.writeText(text);
                                onNotice('已复制派生文案（人工粘贴发布）');
                              }}
                            >
                              复制文案
                            </button>
                          </div>
                        </div>
                      )}
                    </div>
                  </>
                ) : (
                  <p className="insp-empty">当前任务尚未产出成稿。</p>
                )}
              </section>
            )}

            {node.id === 'ed25519' && (() => {
              const latestVerify = pickLatestAuditByAction(trace?.audits, 'verify_review_completed');
              const vp = latestVerify?.payload as
                | { verdict?: string; issue_count?: number; summary?: string; model?: string; issues?: { type?: string; excerpt?: string; reason?: string }[] }
                | undefined;
              return (
              <section className="insp-section">
                <h3>Ed25519 审批硬闸门</h3>
                {vp && (
                  <div className={`insp-invariant-box ${vp.verdict === 'pass' ? 'ok' : ''}`} style={{ flexDirection: 'column', alignItems: 'flex-start', gap: 5 }}>
                    <div className="insp-row-between" style={{ width: '100%' }}>
                      <strong>
                        审校 Agent（verify）：{vp.verdict === 'pass' ? '通过' : '建议修订'}（{vp.issue_count ?? 0} 项）
                      </strong>
                      {vp.model && <code style={{ fontSize: 10.5 }}>{vp.model}</code>}
                    </div>
                    {vp.summary && <span style={{ fontSize: 11.5 }}>{vp.summary}</span>}
                    {Array.isArray(vp.issues) && vp.issues.length > 0 && (
                      <div style={{ display: 'flex', flexDirection: 'column', gap: 3, width: '100%', fontSize: 11 }}>
                        {vp.issues.slice(0, 4).map((it, idx) => (
                          <div key={idx} style={{ padding: '3px 6px', borderRadius: 6, background: 'rgba(255,255,255,0.7)', border: '1px solid #E2E8F0' }}>
                            <strong>[{it.type}]</strong> {it.reason}{it.excerpt ? `（「${it.excerpt}」）` : ''}
                          </div>
                        ))}
                      </div>
                    )}
                    {onRevise && trace?.run.article && (vp.verdict !== 'pass' || (vp.issue_count ?? 0) > 0) && (
                      <div style={{ display: 'flex', flexDirection: 'column', gap: 6, width: '100%', marginTop: 4 }}>
                        <input
                          className="insp-input"
                          style={{ height: 30, fontSize: 11.5 }}
                          placeholder="可选补充修改要求（如：把标题改得更克制）"
                          value={reviseNote}
                          onChange={(e) => setReviseNote(e.target.value)}
                        />
                        <div className="insp-row-between" style={{ gap: 6 }}>
                          <span className="insp-muted" style={{ fontSize: 10.5 }}>
                            修订后重算 SHA-256 并自动再跑一次 verify 复核
                          </span>
                          <button
                            type="button"
                            className="btn-blue mc-sm"
                            disabled={busy || reviseBusy}
                            style={{ whiteSpace: 'nowrap', flexShrink: 0 }}
                            onClick={async () => {
                              setReviseBusy(true);
                              try {
                                const res = await onRevise(reviseNote.trim() || undefined);
                                if (res) {
                                  setReviseResult(res);
                                  setReviseNote('');
                                }
                              } finally {
                                setReviseBusy(false);
                              }
                            }}
                          >
                            {reviseBusy ? '修订复核中…' : '按审校意见修订并复核'}
                          </button>
                        </div>
                      </div>
                    )}
                  </div>
                )}
                {reviseResult && (
                  <div className="insp-invariant-box ok" style={{ flexDirection: 'column', alignItems: 'flex-start', gap: 5 }}>
                    <div className="insp-row-between" style={{ width: '100%' }}>
                      <strong style={{ fontSize: 11.5 }}>已完成修订与二次复核</strong>
                      <button type="button" className="link-btn" onClick={() => setShowReviseDiff((v) => !v)}>
                        {showReviseDiff ? '收起前后对比' : '查看修订前后'}
                      </button>
                    </div>
                    <code style={{ fontSize: 10.5 }}>
                      {shortHash(reviseResult.previous_sha256, 12)} → {shortHash(reviseResult.new_sha256, 12)}
                      {reviseResult.draft_model ? ` · ${reviseResult.draft_model}` : ''}
                    </code>
                    {showReviseDiff && (
                      <div className="insp-mini-grid two" style={{ width: '100%', gap: 6 }}>
                        <div style={{ maxHeight: 160, overflowY: 'auto', whiteSpace: 'pre-wrap', fontSize: 10.5 }}>
                          <span>修订前（{reviseResult.previous_markdown.length} 字）</span>
                          {reviseResult.previous_markdown}
                        </div>
                        <div style={{ maxHeight: 160, overflowY: 'auto', whiteSpace: 'pre-wrap', fontSize: 10.5 }}>
                          <span>修订后（{reviseResult.revised_markdown.length} 字）</span>
                          {reviseResult.revised_markdown}
                        </div>
                      </div>
                    )}
                  </div>
                )}
                {approvalInvalidated && (
                  <div className="insp-dual-hash">
                    <div className="insp-why-head" style={{ color: '#B91C1C' }}>
                      <LockOpen size={14} />
                      <strong>APPROVAL INVALIDATED · 签名哈希失配</strong>
                    </div>
                    <div><span>已签发</span><code>{shortHash(approvalInvalidated.signedHash, 18)}</code></div>
                    <div><span>当前正文</span><code>{shortHash(approvalInvalidated.currentHash, 18)}</code></div>
                    <p>文章改稿导致 SHA-256 变更，旧 Ed25519 令牌已自动作废，必须重新人工签发。</p>
                  </div>
                )}
                {trace?.run.status === 'awaiting_human_approval' && trace.run.article ? (
                  <div className="insp-approval-card">
                    <div className="insp-row-between">
                      <strong>等待人工签发令牌</strong>
                      <span className="rf-status-pill status-wait">待审批</span>
                    </div>
                    <code className="insp-mono-wrap">article_sha256: {trace.run.article.article_sha256}</code>
                    <div className="insp-btn-row">
                      <button type="button" className="btn-danger-outline" disabled={busy} onClick={() => onApprove(false)}>驳回修订</button>
                      <button type="button" className="btn-blue" disabled={busy} onClick={() => onApprove(true)}>批准推草稿箱</button>
                    </div>
                  </div>
                ) : trace?.run.article ? (
                  <div className="insp-approval-card">
                    <div className="insp-mini-grid two">
                      <div><span>当前状态</span><strong>{trace.run.status}</strong></div>
                      <div><span>审计记录</span><strong>{trace.audits.length} 条</strong></div>
                    </div>
                    <code className="insp-mono-wrap">article_sha256: {trace.run.article.article_sha256}</code>
                    <p className="insp-muted" style={{ margin: 0, fontSize: 11.5 }}>
                      {trace.run.status === 'draft_pushed'
                        ? '该篇已推送过草稿；若刚替换了封面图或正文，可重新签发 Ed25519 令牌并再次推入草稿箱（仍仅调用 draft/add）。'
                        : '确认正文无误后，可重新签发 Ed25519 令牌推入微信草稿箱。'}
                    </p>
                    <div className="insp-btn-row">
                      <button type="button" className="btn-blue" disabled={busy} onClick={() => onApprove(true)}>
                        {trace.run.status === 'draft_pushed' ? '重新签发并推草稿箱' : '批准推草稿箱'}
                      </button>
                    </div>
                  </div>
                ) : (
                  <div className="insp-mini-grid two">
                    <div><span>当前状态</span><strong>{trace?.run.status ?? '—'}</strong></div>
                    <div><span>审计记录</span><strong>{trace?.audits.length ?? 0} 条</strong></div>
                  </div>
                )}
              </section>
              );
            })()}

            {node.id === 'wechat-draft' && (() => {
              const lastPush = pickLatestAuditByAction(trace?.audits, 'wechat_draft_add_only');
              const coverSource = (lastPush?.payload as { cover_source?: string } | undefined)?.cover_source;
              return (
                <section className="insp-section">
                  <h3>微信草稿箱状态</h3>
                  <div className="insp-mini-grid two">
                    <div><span>推送状态</span><strong>{trace?.run.status === 'draft_pushed' ? '已写入草稿箱' : '未推送'}</strong></div>
                    <div><span>允许接口</span><strong className="green-ink">仅 draft/add</strong></div>
                  </div>
                  {coverSource && (
                    <div className="insp-mini-grid two" style={{ marginTop: 6 }}>
                      <div><span>最近封面来源</span><strong>{coverSource === 'custom_seaweedfs' ? '自定义 SeaweedFS 封面' : '默认几何图'}</strong></div>
                      <div><span>审计条目</span><strong>{trace?.audits.length ?? 0} 条</strong></div>
                    </div>
                  )}
                  <div className="insp-invariant-box">
                    <ShieldCheck size={15} />
                    <span>适配器代码层面物理不含 <code>/cgi-bin/freepublish</code> 或群发接口。</span>
                  </div>
                </section>
              );
            })()}

            <section className="insp-section">
              <h3>实时 SSE 事件 ({nodeEvents.length})</h3>
              {nodeEvents.length === 0 ? (
                <p className="insp-empty">当前会话无该节点的增量 SSE 帧（已落盘数据见上方）。</p>
              ) : (
                <div className="insp-list">
                  {nodeEvents.map((ev) => (
                    <div key={ev.seq} className="insp-sse-row">
                      <span>#{ev.seq}</span>
                      <code>{ev.event_type}</code>
                      <span>{ev.message}</span>
                    </div>
                  ))}
                </div>
              )}
            </section>
          </>
        )}

        {tab === 'redacted' && (
          <>
            <div className="insp-redact-banner">
              <Shield size={15} />
              <div>
                <strong>服务端三层脱敏已生效</strong>
                <div className="insp-muted">
                  模式：{trace?.redaction_summary?.mode ?? 'server_side_regex_and_key_filter'} · 本次遮蔽{' '}
                  <strong>{trace?.redaction_summary?.masked_count ?? 0}</strong> 项
                  {trace?.redaction_summary?.categories?.length ? `（${trace.redaction_summary.categories.join(', ')}）` : ''}
                </div>
              </div>
            </div>
            <section className="insp-section">
              <h3>Outbox 脱敏载荷（示例）</h3>
              {(trace?.outbox_events ?? []).length === 0 ? (
                <p className="insp-empty">当前主题无 Outbox 事件载荷。</p>
              ) : (
                <pre className="insp-json">
                  {JSON.stringify(
                    trace!.outbox_events.slice(0, 3).map((e) => ({ subject: e.subject, published: Boolean(e.published_at), payload: e.payload })),
                    null,
                    2
                  )}
                </pre>
              )}
            </section>
            <section className="insp-section">
              <h3>脱敏规则清单</h3>
              <ul className="insp-rule-list">
                <li><code>URL_SECRET</code> — 遮蔽 access_token / appsecret / X-Amz-Signature</li>
                <li><code>AUTH</code> — 遮蔽 Bearer / Basic / Cookie / Set-Cookie</li>
                <li><code>KEY</code> — 遮蔽 sk-* / AKIA* / PEM 私钥块</li>
                <li><code>PASS</code> — 遮蔽 PG/NATS/Redis 连接串内嵌密码</li>
                <li><code>INTERNAL_IP</code> — 遮蔽 169.254.169.254 元数据地址</li>
              </ul>
            </section>
          </>
        )}

        {tab === 'contract' && (
          <>
            <section className="insp-section">
              <h3>SHA-256 哈希审计链</h3>
              {(trace?.audits ?? []).length === 0 ? (
                <p className="insp-empty">审批、驳回或改稿后将写入只追加审计链。</p>
              ) : (
                <div className="insp-list">
                  {trace!.audits.map((a) => (
                    <div key={a.seq_id} className="insp-item">
                      <div className="insp-row-between">
                        <strong>#{a.seq_id} {a.action}</strong>
                        <span className="insp-muted">{a.actor_id}</span>
                      </div>
                      <code className="insp-mono-muted">
                        {shortHash(a.prev_entry_hash, 10)} → {shortHash(a.entry_hash, 10)}
                      </code>
                    </div>
                  ))}
                </div>
              )}
            </section>

            <section className="insp-section">
              <h3>关联 Rust Crates（点击切至代码边界）</h3>
              <div className="insp-chip-wrap">
                {node.crates.map((c) => (
                  <button key={c} type="button" className="insp-crate-btn" onClick={() => onJumpCrates(c)}>
                    {c}
                  </button>
                ))}
              </div>
            </section>

            <section className="insp-section">
              <h3>契约与合规红线</h3>
              <div className="insp-invariant-box ok">
                <CheckCircle2 size={15} />
                <span>OpenAPI 3.1 与实时架构清单均由 <code>intel-gateway</code> 动态暴露，零手工抄写。</span>
              </div>
              <div className="insp-link-row">
                <a href="/openapi.json" target="_blank" rel="noreferrer">OpenAPI 3.1 JSON <ExternalLink size={12} /></a>
                <a href="/api/v1/architecture/manifest" target="_blank" rel="noreferrer">Workspace Manifest <ExternalLink size={12} /></a>
              </div>
            </section>
          </>
        )}
      </div>
    </aside>
  );
}
