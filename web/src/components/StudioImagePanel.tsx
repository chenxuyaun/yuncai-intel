import { Copy, Download, ImageIcon, RefreshCw, X } from 'lucide-react';
import type { RunTraceData } from '../types';

export interface StudioImageItem {
  image_id: string;
  index: number;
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
  const art = trace.run.artifact_json as
    | { kind?: string; size?: string; expanded_prompts?: string[]; images?: StudioImageItem[] }
    | null
    | undefined;
  const images = Array.isArray(art?.images) ? art!.images! : [];
  const status = trace.run.status;
  const failedOrInterrupted = status === 'failed' || status === 'interrupted';

  return (
    <aside className="insp-drawer" aria-label="生图工作流产物">
      <div className="insp-head">
        <div className="insp-head-main">
          <div className="insp-title-row">
            <h2>生图工作流产物</h2>
            <span className={`rf-status-pill status-${status === 'completed' ? 'done' : failedOrInterrupted ? 'error' : 'active'}`}>
              {status}
            </span>
          </div>
          <p className="insp-sub">
            image_batch · 可插拔流程 · {trace.run.id.slice(0, 8)}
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

        {failedOrInterrupted && (
          <section className="insp-section">
            <div className="insp-dual-hash">
              <strong style={{ color: '#B91C1C', fontSize: 12 }}>
                {status === 'interrupted' ? '生图任务已中断' : '生图任务失败'}
              </strong>
              {trace.run.error && <p className="insp-p-sm">{trace.run.error}</p>}
              <button type="button" className="btn-blue" disabled={busy} onClick={() => onRetry(trace.run.id)}>
                <RefreshCw size={13} /> 一键重试生图
              </button>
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
              <span>{failedOrInterrupted ? '未生成产物' : '正在扩写提示词并生成图片，请稍候…'}</span>
            </div>
          ) : (
            <div style={{ display: 'flex', flexDirection: 'column', gap: 12 }}>
              {images.map((img) => (
                <div key={img.image_id} className="insp-stat-card" style={{ gap: 7 }}>
                  <a href={img.preview_url} target="_blank" rel="noreferrer" title="点击新标签页查看大图">
                    <img
                      src={img.preview_url}
                      alt={img.prompt.slice(0, 40)}
                      style={{ width: '100%', borderRadius: 8, border: '1px solid #E2E8F0', background: '#F8FAFC', display: 'block', cursor: 'zoom-in' }}
                    />
                  </a>
                  <div className="insp-row-between" style={{ fontSize: 11 }}>
                    <strong>#{img.index} · {img.content_type}</strong>
                    <span className="tabular insp-muted">
                      {Math.round(img.bytes / 1024)} KB · {img.latency_ms}ms
                      {img.pricing_unknown ? ' · 未定价' : ''}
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
                        onNotice('已复制扩写提示词');
                      }}
                    >
                      复制提示词
                    </button>
                    <a
                      href={img.preview_url}
                      download={`studio-${img.index}.${img.content_type.split('/')[1] || 'png'}`}
                      className="link-btn"
                      style={{ textDecoration: 'none', marginLeft: 'auto' }}
                    >
                      <Download size={12} style={{ verticalAlign: -2 }} /> 下载
                    </a>
                  </div>
                </div>
              ))}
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
