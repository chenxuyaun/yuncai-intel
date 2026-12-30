import { Server, Database, Cloud, Shield } from 'lucide-react';
import { ARCH_NODES, DEPLOY_EXTRAS, type ImplStatus } from '../data/archData';
import type { HealthDto, RunTraceData } from '../types';

interface Props {
  health: HealthDto | null;
  trace: RunTraceData | null;
  onInspectNode: (id: string) => void;
}

const ZONE_META = [
  { id: 'edge', title: 'Edge 入口', en: 'HTTP · SSE · WS · MCP', icon: Shield, color: '#2563EB', bg: '#EFF6FF' },
  { id: 'compute', title: 'Rust 核心计算面', en: '4 独立进程 · tonic gRPC', icon: Server, color: '#7C3AED', bg: '#F5F3FF' },
  { id: 'data', title: '状态与事件底座', en: 'PG18 · NATS · SeaweedFS', icon: Database, color: '#16A34A', bg: '#F0FDF4' },
  { id: 'external', title: '受控外部出口', en: 'DeepSeek · 微信草稿箱', icon: Cloud, color: '#D97706', bg: '#FFFBEB' },
] as const;

const NODE_ZONE: Record<string, 'edge' | 'compute' | 'data' | 'external'> = {
  gateway: 'edge',
  orchestrator: 'compute',
  ingestor: 'compute',
  decomposer: 'compute',
  seaweedfs: 'data',
  outbox: 'data',
  nats: 'data',
  kb: 'data',
  evidence: 'compute',
  writer: 'external',
  ed25519: 'edge',
  'wechat-draft': 'external',
};

function statusBadge(st: ImplStatus, ok: boolean) {
  if (st === 'DORMANT') return { cls: 'dormant', label: 'DORMANT · 未启用' };
  if (st === 'PLANNED') return { cls: 'planned', label: 'PLANNED · 规划中' };
  return ok ? { cls: 'done', label: 'LIVE · 已连接' } : { cls: 'idle', label: 'LIVE · 待测' };
}

export function DeploymentView({ health, trace, onInspectNode }: Props) {
  const isOk = (id: string) => {
    if (id === 'gateway') return Boolean(health?.ok);
    if (id === 'outbox' || id === 'kb') return Boolean(health?.postgres_connected);
    if (id === 'nats') return Boolean(trace?.nats?.available);
    if (id === 'seaweedfs') return (trace?.counts.snapshots ?? 0) > 0;
    if (id === 'writer') return Boolean(health?.deepseek_configured);
    return Boolean(health?.ok);
  };

  return (
    <div className="dep-shell">
      <div className="dep-legend">
        <span><strong>主机边界：</strong>单机 Docker Compose + 4 个本地 Rust 进程</span>
        <div className="dep-legend-pills">
          <span className="rf-status-pill status-done"><span className="rf-status-dot status-done" />LIVE 运行中</span>
          <span className="rf-status-pill status-dormant"><span className="rf-status-dot status-dormant" />DORMANT 已实现未启用</span>
          <span className="rf-status-pill status-planned"><span className="rf-status-dot status-planned" />PLANNED 规划中</span>
        </div>
      </div>

      <div className="dep-grid">
        {ZONE_META.map((zone) => {
          const Icon = zone.icon;
          const liveNodes = ARCH_NODES.filter((n) => NODE_ZONE[n.id] === zone.id);
          const extras = DEPLOY_EXTRAS.filter((e) => e.zone === zone.id);
          return (
            <section key={zone.id} className="dep-zone" style={{ backgroundColor: zone.bg }}>
              <div className="dep-zone-head">
                <div className="dep-zone-icon" style={{ backgroundColor: zone.color }}>
                  <Icon size={15} color="#fff" />
                </div>
                <div>
                  <h3>{zone.title}</h3>
                  <small>{zone.en}</small>
                </div>
              </div>
              <div className="dep-card-stack">
                {liveNodes.map((n) => {
                  const b = statusBadge(n.implStatus, isOk(n.id));
                  return (
                    <button key={n.id} type="button" className="dep-card live" onClick={() => onInspectNode(n.id)}>
                      <div className="insp-row-between">
                        <strong>{n.name}</strong>
                        <span className={`rf-status-pill status-${b.cls}`}>{b.label}</span>
                      </div>
                      <code className="dep-endpoint">{n.endpoint}</code>
                      <span className="dep-sol">{n.solution}</span>
                    </button>
                  );
                })}
                {extras.map((e) => {
                  const b = statusBadge(e.implStatus, false);
                  return (
                    <div key={e.id} className={`dep-card ${e.implStatus.toLowerCase()}`}>
                      <div className="insp-row-between">
                        <strong>{e.name}</strong>
                        <span className={`rf-status-pill status-${b.cls}`}>{b.label}</span>
                      </div>
                      <code className="dep-endpoint">{e.flag}</code>
                      <span className="dep-sol">{e.solution}</span>
                    </div>
                  );
                })}
              </div>
            </section>
          );
        })}
      </div>
    </div>
  );
}
