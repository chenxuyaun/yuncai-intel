import { Copy, Download, ImageIcon, RefreshCw, X } from 'lucide-react';
import { withQueryToken } from '../utils/apiAuth';
import type { RunTraceData } from '../types';

export interface StudioImageItem {
  image_id: string;
  index: number;
  caption?: string;
  prompt: string;
  size: string;
  content_type: string;
  bytes: number;
  s3_uri: string;
  preview_url: string;
  provider_id: string;
  model: string;
  latency_ms: number;
  pricing_unknown?: boolean;
}

interface Props {
  trace: RunTraceData;
  busy: boolean;
  onRetry: (runId: string) => void;
  onNotice: (msg: string) => void;
  onClose?: () => void;
}

export function StudioImagePanel({ trace, busy, onRetry, onNotice, onClose }: Props) {
  const isXhs = trace.run.workflow_kind === 'xhs_card';
  const art = trace.run.artifact_json as
    | {
        kind?: string;
        title?: string;
        body?: string;
        tags?: string[];
        size?: string;
        expanded_prompts?: string[];
        images?: StudioImageItem[];
        failures?: { index: number; error: string }[];
      }
    | null
    | undefined;
  const images = Array.isArray(art?.images) ? art!.images! : [];
  const failures = Array.isArray(art?.failures) ? art!.failures! : [];
  const status = trace.run.status;
  const failedOrInterrupted = status === 'failed' || status === 'interrupted';

  return (
    <aside className="insp-drawer" aria-label={isXhs ? '小红书图文套图产物' : '生图工作流产物'}>
      <div className="insp-head">
        <div className="insp-head-main">
          <div className="insp-title-row">
            <h2>{isXhs ? '小红书套图产物' : '生图工作流产物'}</h2>
            <span className={`rf-status-pill status-${status === 'completed' ? 'done' : failedOrInterrupted ? 'error' : 'active'}`}>
              {status}
            </span>
          </div>
          <p className="insp-sub">
            {trace.run.workflow_kind ?? 'image_batch'} · 可插拔流程 · {trace.run.id.slice(0, 8)}
          </p>
        </div>
        {onClose && (
          <button type="button" className="icon-btn" onClick={onClose} aria-label="关闭面板">
            <X size={16} />
          </button>
        )}
      </div>

      <div className="insp-body">
        <section className="insp-section">
          <h3>主题与预算</h3>
          <p className="insp-p-sm">{trace.run.objective}</p>
          <div className="insp-mini-grid two tabular">
            <div><span>张数</span><strong>{images.length}</strong></div>
            <div><span>尺寸</span><strong>{art?.size ?? '—'}</strong></div>
            <div><span>耗时</span><strong>{trace.checkpoints.reduce((a, c) => a + c.latency_ms, 0)}ms</strong></div>
            <div><span>费用</span><strong>${trace.run.usage.cost_usd.toFixed(4)}</strong></div>
          </div>
        </section>

        {isXhs && art?.title && (
          <section className="insp-section">
            <div className="insp-row-between">
              <h3>小红书文案（manual-copy）</h3>
              <button
                type="button"
                className="link-btn"
                onClick={() => {
                  const tags = Array.isArray(art.tags) ? art.tags.map((t) => (t.startsWith('#') ? t : `#${t}`)).join(' ') : '';
                  const full = `${art.title}\n\n${art.body ?? ''}\n\n${tags}`.trim();
                  void navigator.clipboard.writeText(full);
                  onNotice('已复制标题、正文与标签');
                }}
              >
                <Copy size={12} style={{ verticalAlign: -2 }} /> 复制全套文案
              </button>
            </div>
            <div className="insp-stat-card" style={{ gap: 6 }}>
              <strong style={{ fontSize: 13 }}>{art.title}</strong>
              {art.body && (
                <div style={{ whiteSpace: 'pre-wrap', fontSize: 12, lineHeight: 1.55, maxHeight: 180, overflowY: 'auto' }}>
                  {art.body}
                </div>
              )}
              {Array.isArray(art.tags) && art.tags.length > 0 && (
                <div style={{ display: 'flex', flexWrap: 'wrap', gap: 5 }}>
                  {art.tags.map((t) => (
                    <span key={t} className="insp-pill-gray">#{t.replace(/^#/, '')}</span>
                  ))}
                </div>
              )}
            </div>
          </section>
        )}

        {(failedOrInterrupted || failures.length > 0) && (
          <section className="insp-section">
            <div className="insp-dual-hash">
              <strong style={{ color: '#B91C1C', fontSize: 12 }}>
                {failedOrInterrupted ? (status === 'interrupted' ? '任务已中断' : '任务执行失败') : `部分页失败（${failures.length}）`}
              </strong>
              {trace.run.error && <p className="insp-p-sm">{trace.run.error}</p>}
              {failedOrInterrupted && (
                <button type="button" className="btn-blue" disabled={busy} onClick={() => onRetry(trace.run.id)}>
                  <RefreshCw size={13} /> 一键重试
                </button>
              )}
            </div>
          </section>
        )}

        <section className="insp-section">
          <div className="insp-row-between">
            <h3>SeaweedFS 作品画廊 ({images.length})</h3>
            <span className="insp-muted" style={{ fontSize: 11 }}>真实原始字节</span>
          </div>
          {images.length === 0 ? (
            <div className="insp-empty" style={{ display: 'flex', alignItems: 'center', gap: 6 }}>
              <ImageIcon size={15} />
              <span>{failedOrInterrupted ? '未生成产物' : '正在策划并生成图片，请稍候…'}</span>
            </div>
          ) : (
            <div style={{ display: 'flex', flexDirection: 'column', gap: 12 }}>
              {images.map((img) => {
                const imgUrl = withQueryToken(img.preview_url);
                return (
                  <div key={img.image_id} className="insp-stat-card" style={{ gap: 7 }}>
                    <a href={imgUrl} target="_blank" rel="noreferrer" title="点击新标签页查看大图">
                      <img
                        src={imgUrl}
                        alt={img.caption || img.prompt.slice(0, 40)}
                        style={{ width: '100%', borderRadius: 8, border: '1px solid #E2E8F0', background: '#F8FAFC', display: 'block', cursor: 'zoom-in' }}
                      />
                    </a>
                    <div className="insp-row-between" style={{ fontSize: 11 }}>
                      <strong>#{img.index}{img.caption ? ` · ${img.caption}` : ''} · {img.content_type}</strong>
                      <span className="tabular insp-muted">
                        {Math.round(img.bytes / 1024)} KB · {img.latency_ms}ms
                      </span>
                    </div>
                    <p className="insp-p-sm" style={{ margin: 0 }}>{img.prompt}</p>
                    <div style={{ display: 'flex', gap: 8 }}>
                      <button
                        type="button"
                        className="link-btn"
                        onClick={() => {
                          void navigator.clipboard.writeText(`${window.location.origin}${img.preview_url}`);
                          onNotice('已复制图片预览链接');
                        }}
                      >
                        <Copy size={12} style={{ verticalAlign: -2 }} /> 复制链接
                      </button>
                      <button
                        type="button"
                        className="link-btn"
                        onClick={() => {
                          void navigator.clipboard.writeText(img.prompt);
                          onNotice('已复制提示词');
                        }}
                      >
                        复制提示词
                      </button>
                      <a
                        href={imgUrl}
                        download={`${isXhs ? 'xhs' : 'studio'}-${img.index}.${img.content_type.split('/')[1] || 'png'}`}
                        className="link-btn"
                        style={{ textDecoration: 'none', marginLeft: 'auto' }}
                      >
                        <Download size={12} style={{ verticalAlign: -2 }} /> 下载
                      </a>
                    </div>
                  </div>
                );
              })}
            </div>
          )}
        </section>

        {trace.checkpoints.length > 0 && (
          <section className="insp-section">
            <h3>真实检查点（PG18）</h3>
            {trace.checkpoints.map((cp) => (
              <div key={cp.id} className="insp-stat-card">
                <div className="insp-row-between">
                  <strong>{cp.node_name}</strong>
                  <span className="tabular insp-accent">{cp.latency_ms}ms</span>
                </div>
                <p className="insp-p-sm">{cp.summary}</p>
              </div>
            ))}
          </section>
        )}
      </div>
    </aside>
  );
}
