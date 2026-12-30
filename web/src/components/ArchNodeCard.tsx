import { memo } from 'react';
import { Handle, Position, type NodeProps } from '@xyflow/react';
import {
  BookOpen,
  Database,
  DatabaseZap,
  DownloadCloud,
  GitBranch,
  Globe,
  Lock,
  LockOpen,
  MessageCircle,
  MessageSquare,
  PenLine,
  ShieldCheck,
  Workflow,
} from 'lucide-react';
import type { ArchNodeDef, RuntimeStatus } from '../data/archData';

export interface FanoutSquare {
  id: string;
  state: 'done' | 'wait' | 'error';
  title: string;
}

export interface ArchNodeData extends Record<string, unknown> {
  def: ArchNodeDef;
  status: RuntimeStatus;
  metric: string;
  showAdr: boolean;
  dimmed: boolean;
  focused: boolean;
  fanout?: FanoutSquare[];
  approvalInvalidated?: boolean;
}

const ICONS = {
  gateway: Globe,
  workflow: Workflow,
  'download-cloud': DownloadCloud,
  database: Database,
  'database-zap': DatabaseZap,
  'message-queue': MessageSquare,
  'git-branch': GitBranch,
  'book-open': BookOpen,
  lock: Lock,
  'pen-line': PenLine,
  'shield-check': ShieldCheck,
  'message-circle': MessageCircle,
} as const;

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

function ArchNodeCardInner({ data, selected }: NodeProps) {
  const { def, status, metric, showAdr, dimmed, focused, fanout, approvalInvalidated } = data as ArchNodeData;
  const Icon = ICONS[def.icon];
  const isSelected = Boolean(selected || focused);

  return (
    <div
      className={`rf-arch-card accent-${def.accent} status-${status} ${approvalInvalidated ? 'is-invalidated' : ''} ${isSelected ? 'is-selected' : ''} ${showAdr ? 'is-expanded' : ''} ${dimmed ? 'is-dimmed' : ''}`}
      role="button"
      aria-label={`${def.name} · ${approvalInvalidated ? '审批失效' : STATUS_LABEL[status]}`}
    >
      <Handle type="target" position={Position.Left} id="left" className="rf-handle" />
      <Handle type="target" position={Position.Top} id="top" className="rf-handle" />
      <Handle type="source" position={Position.Right} id="right" className="rf-handle" />
      <Handle type="source" position={Position.Bottom} id="bottom" className="rf-handle" />

      <div className="rf-card-head">
        <div className={`rf-icon-box accent-${approvalInvalidated ? 'red' : def.accent}`}>
          {approvalInvalidated ? <LockOpen size={17} strokeWidth={1.9} /> : <Icon size={17} strokeWidth={1.9} />}
        </div>
        <div className="rf-card-titles">
          <div className="rf-card-name">{def.name}</div>
          <div className="rf-card-endpoint">{def.endpoint}</div>
        </div>
        <span className={`rf-status-pill status-${approvalInvalidated ? 'error' : status}`}>
          <span className={`rf-status-dot status-${approvalInvalidated ? 'error' : status}`} />
          {approvalInvalidated ? '审批失效' : STATUS_LABEL[status]}
        </span>
      </div>

      <div className="rf-card-solution">{def.solution}</div>

      <div className="rf-card-solves">
        <span className="rf-solves-tag">解决</span>
        <span className="rf-solves-text">{def.solves}</span>
      </div>

      {fanout && fanout.length > 0 && (
        <div className="rf-fanout-strip" title={`1→${fanout.length} 快照并发解构矩阵`}>
          <span className="rf-fanout-label">×{fanout.length}</span>
          <div className="rf-fanout-grid">
            {fanout.slice(0, 16).map((sq) => (
              <span key={sq.id} className={`rf-fanout-sq ${sq.state}`} title={sq.title} />
            ))}
          </div>
        </div>
      )}

      {approvalInvalidated && (
        <div className="rf-broken-lock">
          <LockOpen size={12} />
          <span>正文已改动，旧 Ed25519 审批已失效</span>
        </div>
      )}

      {showAdr && (
        <div className="rf-adr-block">
          <div className="rf-adr-row">
            <span>抽象</span>
            <p>{def.abstraction}</p>
          </div>
          <div className="rf-adr-row">
            <span>取舍</span>
            <p>{def.whyNot}</p>
          </div>
          <div className="rf-tech-row">
            {def.tech.map((t) => (
              <code key={t}>{t}</code>
            ))}
          </div>
        </div>
      )}

      <div className="rf-card-foot tabular">
        <span className="rf-metric">{metric}</span>
        {!showAdr && (
          <div className="rf-mini-tech">
            {def.tech.slice(0, 2).map((t) => (
              <code key={t}>{t}</code>
            ))}
          </div>
        )}
      </div>
    </div>
  );
}

export const ArchNodeCard = memo(ArchNodeCardInner);

export interface LaneNodeData extends Record<string, unknown> {
  tag: string;
  title: string;
  en: string;
  bg: string;
  border: string;
  badgeBg: string;
  badgeInk: string;
  width: number;
  height: number;
}

function LaneGroupNodeInner({ data }: NodeProps) {
  const d = data as LaneNodeData;
  return (
    <div
      className="rf-lane-box"
      style={{
        width: d.width,
        height: d.height,
        backgroundColor: d.bg,
        borderColor: d.border,
      }}
    >
      <div className="rf-lane-rail">
        <span className="rf-lane-badge" style={{ backgroundColor: d.badgeBg, color: d.badgeInk }}>
          {d.tag}
        </span>
        <div className="rf-lane-title">{d.title}</div>
        <div className="rf-lane-en">{d.en}</div>
      </div>
    </div>
  );
}

export const LaneGroupNode = memo(LaneGroupNodeInner);
